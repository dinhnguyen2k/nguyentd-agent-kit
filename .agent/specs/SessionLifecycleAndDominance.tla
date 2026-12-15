---- MODULE SessionLifecycleAndDominance ----
EXTENDS Integers, FiniteSets

CONSTANTS
    AllowStaleUnlinkReclaim,     \* TRUE tái hiện lỗi unlink cướp khóa ở common.rs cũ
    AllowUnlockedTodoWrite,      \* TRUE tái hiện lỗi update_session_todo_state không khóa ở lifecycle.rs cũ
    AllowDefaultBuildDominance   \* TRUE tái hiện lỗi dotnet-build:default xóa nhầm HR.API.csproj

Procs == {1, 2}
Scopes == {"fe_1_quick", "fe_1_full", "fe_multi_full", "be_csproj", "be_default_changed", "be_sln"}

\* Quan hệ bao phủ thực sự (ground-truth semantic coverage): lệnh xanh G có thực sự kiểm tra hết phạm vi R không?
TrulyCovers(g, r) ==
    \/ g = r
    \/ (g = "fe_1_full" /\ r = "fe_1_quick")
    \/ (g = "fe_multi_full" /\ r \in {"fe_1_quick", "fe_1_full", "fe_multi_full"})
    \/ (g = "be_sln" /\ r \in {"be_csproj", "be_default_changed", "be_sln"})

\* Hàm check_scope_dominates trong mã Rust (có công tắc bật lỗi cũ để TLC tìm phản ví dụ)
CodeDominates(g, r) ==
    \/ TrulyCovers(g, r)
    \/ (AllowDefaultBuildDominance /\ g = "be_default_changed" /\ r = "be_csproj")

VARIABLES
    lockHolder,         \* -1 = stale, 0 = free, 1..2 = PID đang giữ khóa
    pc,                 \* Trạng thái tiến trình giữ khóa: "idle" | "saw_stale" | "in_cs"
    diskDirty,          \* BOOLEAN: session JSON trên đĩa có ghi nhận dirtyFiles không
    diskRedScopes,      \* SUBSET Scopes: checkFailures đang lưu trên đĩa
    diskTodo,           \* 0..2: todoOpenCount trên đĩa
    truthDirty,         \* BOOLEAN: sự thật mặt đất - có tệp mã sửa chưa qua kiểm tra không
    truthUnverifiedRed, \* SUBSET Scopes: sự thật mặt đất - các kiểm chứng đỏ chưa được lệnh TrulyCovers chạy xanh
    todoReaderSnap,     \* Bản chụp không khóa của tiến trình song song UpdateSteps (None hoặc record)
    stopAllowed         \* BOOLEAN: cổng Stop có cho phép kết thúc lượt không

vars == <<lockHolder, pc, diskDirty, diskRedScopes, diskTodo, truthDirty, truthUnverifiedRed, todoReaderSnap, stopAllowed>>

Init ==
    /\ lockHolder = -1
    /\ pc = [p \in Procs |-> "idle"]
    /\ diskDirty = FALSE
    /\ diskRedScopes = {}
    /\ diskTodo = 0
    /\ truthDirty = FALSE
    /\ truthUnverifiedRed = {}
    /\ todoReaderSnap = [active |-> FALSE, dirty |-> FALSE, red |-> {}]
    /\ stopAllowed = FALSE

\* --- Mô hình hóa khóa tệp: User-space O_EXCL + unlink (cũ) vs Kernel flock (mới) ---
ObserveStaleLock(p) ==
    /\ AllowStaleUnlinkReclaim
    /\ pc[p] = "idle"
    /\ lockHolder = -1
    /\ pc' = [pc EXCEPT ![p] = "saw_stale"]
    /\ UNCHANGED <<lockHolder, diskDirty, diskRedScopes, diskTodo, truthDirty, truthUnverifiedRed, todoReaderSnap, stopAllowed>>

UnlinkAfterSawStale(p) ==
    /\ AllowStaleUnlinkReclaim
    /\ pc[p] = "saw_stale"
    \* Lỗi kinh điển: p xóa đường dẫn lock_path bất kể lúc này tiến trình khác đã chiếm khóa mới!
    /\ lockHolder' = 0
    /\ pc' = [pc EXCEPT ![p] = "idle"]
    /\ UNCHANGED <<diskDirty, diskRedScopes, diskTodo, truthDirty, truthUnverifiedRed, todoReaderSnap, stopAllowed>>

AcquireLock(p) ==
    /\ pc[p] = "idle"
    /\ \/ lockHolder = 0
       \/ (~AllowStaleUnlinkReclaim /\ lockHolder = -1) \* Kernel flock thu hồi tự động khi fd cũ đóng, không bao giờ unlink!
    /\ lockHolder' = p
    /\ pc' = [pc EXCEPT ![p] = "in_cs"]
    /\ UNCHANGED <<diskDirty, diskRedScopes, diskTodo, truthDirty, truthUnverifiedRed, todoReaderSnap, stopAllowed>>

ReleaseLock(p) ==
    /\ pc[p] = "in_cs"
    /\ lockHolder = p
    /\ lockHolder' = 0
    /\ pc' = [pc EXCEPT ![p] = "idle"]
    /\ UNCHANGED <<diskDirty, diskRedScopes, diskTodo, truthDirty, truthUnverifiedRed, todoReaderSnap, stopAllowed>>

\* --- Các thao tác vòng đời dưới khóa mutate_single_session ---
EditCodeLocked ==
    /\ lockHolder = 0
    /\ diskDirty' = TRUE
    /\ truthDirty' = TRUE
    /\ stopAllowed' = FALSE
    /\ UNCHANGED <<lockHolder, pc, diskRedScopes, diskTodo, truthUnverifiedRed, todoReaderSnap>>

CheckFailedLocked(s) ==
    /\ lockHolder = 0
    /\ s \in {"fe_multi_full", "be_csproj"}
    /\ diskRedScopes' = diskRedScopes \cup {s}
    /\ truthUnverifiedRed' = truthUnverifiedRed \cup {s}
    /\ stopAllowed' = FALSE
    /\ UNCHANGED <<lockHolder, pc, diskDirty, diskTodo, truthDirty, todoReaderSnap>>

CheckPassedLocked(g) ==
    /\ lockHolder = 0
    /\ diskRedScopes' = {r \in diskRedScopes : ~CodeDominates(g, r)}
    /\ truthUnverifiedRed' = {r \in truthUnverifiedRed : ~TrulyCovers(g, r)}
    /\ diskDirty' = IF g \in {"fe_multi_full", "be_sln"} THEN FALSE ELSE diskDirty
    /\ truthDirty' = IF g \in {"fe_multi_full", "be_sln"} THEN FALSE ELSE truthDirty
    /\ stopAllowed' = FALSE
    /\ UNCHANGED <<lockHolder, pc, diskTodo, todoReaderSnap>>

\* --- Song song UpdateSteps: Không khóa (cũ) vs Có khóa mutate_single_session (mới) ---
BeginUnlockedTodoRead ==
    /\ AllowUnlockedTodoWrite
    /\ ~todoReaderSnap.active
    /\ todoReaderSnap' = [active |-> TRUE, dirty |-> diskDirty, red |-> diskRedScopes]
    /\ UNCHANGED <<lockHolder, pc, diskDirty, diskRedScopes, diskTodo, truthDirty, truthUnverifiedRed, stopAllowed>>

CommitUnlockedTodoWrite ==
    /\ AllowUnlockedTodoWrite
    /\ todoReaderSnap.active
    \* Ghi đè bản chụp cũ lên đĩa, làm bay mất dirtyFiles và checkFailures vừa ghi bởi luồng song song!
    /\ diskDirty' = todoReaderSnap.dirty
    /\ diskRedScopes' = todoReaderSnap.red
    /\ diskTodo' = 1
    /\ todoReaderSnap' = [active |-> FALSE, dirty |-> FALSE, red |-> {}]
    /\ stopAllowed' = FALSE
    /\ UNCHANGED <<lockHolder, pc, truthDirty, truthUnverifiedRed>>

LockedTodoWrite ==
    /\ ~AllowUnlockedTodoWrite
    /\ lockHolder = 0
    /\ diskTodo' = IF diskTodo < 2 THEN diskTodo + 1 ELSE 0
    /\ stopAllowed' = FALSE
    /\ UNCHANGED <<lockHolder, pc, diskDirty, diskRedScopes, truthDirty, truthUnverifiedRed, todoReaderSnap>>

\* --- Cổng Stop (evaluate_main_stop_gate / check_subagent_stop_gate) ---
AttemptStopGate ==
    /\ stopAllowed' = (~diskDirty /\ diskRedScopes = {})
    /\ UNCHANGED <<lockHolder, pc, diskDirty, diskRedScopes, diskTodo, truthDirty, truthUnverifiedRed, todoReaderSnap>>

Next ==
    \/ \E p \in Procs : ObserveStaleLock(p) \/ UnlinkAfterSawStale(p) \/ AcquireLock(p) \/ ReleaseLock(p)
    \/ EditCodeLocked
    \/ \E s \in {"fe_multi_full", "be_csproj"} : CheckFailedLocked(s)
    \/ \E g \in Scopes : CheckPassedLocked(g)
    \/ BeginUnlockedTodoRead
    \/ CommitUnlockedTodoWrite
    \/ LockedTodoWrite
    \/ AttemptStopGate

\* ================= BẤT BIẾN AN TOÀN (SAFETY INVARIANTS) =================
\* 1. Loại trừ tương hỗ tuyệt đối: Không bao giờ có 2 tiến trình cùng ở trong Critical Section.
InvMutualExclusion ==
    Cardinality({p \in Procs : pc[p] = "in_cs"}) <= 1

\* 2. Bảo toàn nợ kiểm chứng: Mọi lỗi đỏ thực tế chưa được kiểm tra bao phủ (TrulyCovers) BẮT BUỘC còn nằm trong diskRedScopes.
InvNoLostRedDebt ==
    truthUnverifiedRed \subseteq diskRedScopes

\* 3. Cổng Stop an toàn tuyệt đối: Nếu StopGate cho phép dừng, tuyệt đối không còn code bẩn hay lỗi đỏ thực tế nào bị lọt!
InvStopGateSoundness ==
    stopAllowed => (~truthDirty /\ truthUnverifiedRed = {})

====
