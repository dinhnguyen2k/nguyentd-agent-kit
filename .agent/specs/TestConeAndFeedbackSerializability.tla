---- MODULE TestConeAndFeedbackSerializability ----
EXTENDS Naturals, FiniteSets, Sequences

CONSTANTS
    AllowBuildOnlyManifestWrite, \* TRUE tái hiện lỗi ensure-rust-tools.sh ghi manifest khi không chạy --test
    AllowMidTestToctouCommit,    \* TRUE tái hiện lỗi sửa file giữa lúc cargo test chạy vẫn ghi đè manifest mới
    AllowUnlockedFeedbackWrite   \* TRUE tái hiện lỗi 2 hook song song ghi đè mất bản ghi FEEDBACK.jsonl

Modules == {"leaf", "caller", "isolated"}
MaxVer == 2
Writers == {1, 2}

\* caller phụ thuộc vào leaf; isolated độc lập
RevClosure(changed) ==
    IF "leaf" \in changed THEN changed \cup {"leaf", "caller"} ELSE changed

AffectedCone(manifest, disk) ==
    LET diff == {m \in Modules : manifest[m] /= disk[m]}
    IN RevClosure(diff)

VARIABLES
    diskVer,        \* [Modules -> 0..MaxVer]: phiên bản mã nguồn hiện tại trên đĩa
    testedManifest, \* [Modules -> 0..MaxVer]: bảng băm lưu tại ${BIN}.tested.manifest
    provenGreen,    \* SUBSET Modules: tập mô-đun mà phiên bản hiện tại (cùng mọi phụ thuộc) đã thực sự PASS cargo test
    testRunner,     \* Trạng thái tiến trình cargo test đang chạy (active, preSnap, cone)
    fbDisk,         \* SUBSET Writers: tập các sự kiện feedback đã ghi bền vững trên đĩa
    fbIds,          \* Sequence các ID đã cấp phát trong FEEDBACK.jsonl
    fbSnap          \* [Writers -> record]: trạng thái đọc-sửa-ghi song song của các luồng hook

vars == <<diskVer, testedManifest, provenGreen, testRunner, fbDisk, fbIds, fbSnap>>

Init ==
    /\ diskVer = [m \in Modules |-> 0]
    /\ testedManifest = [m \in Modules |-> 0]
    /\ provenGreen = Modules
    /\ testRunner = [active |-> FALSE, preSnap |-> [m \in Modules |-> 0], cone |-> {}]
    /\ fbDisk = {}
    /\ fbIds = <<>>
    /\ fbSnap = [w \in Writers |-> [reading |-> FALSE, seenDisk |-> {}, nextId |-> 0, done |-> FALSE]]

\* --- 1. Mô-đun Rust thay đổi trên đĩa ---
EditModule(m) ==
    /\ diskVer[m] < MaxVer
    /\ diskVer' = [diskVer EXCEPT ![m] = @ + 1]
    \* Khi m đổi, cả m và mọi mô-đun phụ thuộc ngược vào m không còn được chứng minh xanh ở phiên bản mới!
    /\ provenGreen' = provenGreen \ RevClosure({m})
    /\ UNCHANGED <<testedManifest, testRunner, fbDisk, fbIds, fbSnap>>

\* --- 2. Chạy build không kèm --test ---
BuildWithoutTest ==
    /\ ~testRunner.active
    /\ testedManifest' = IF AllowBuildOnlyManifestWrite THEN diskVer ELSE testedManifest
    /\ UNCHANGED <<diskVer, provenGreen, testRunner, fbDisk, fbIds, fbSnap>>

\* --- 3. Chạy ensure-rust-tools.sh --test (rust-test-cone) ---
StartTestAffected ==
    /\ ~testRunner.active
    /\ LET cone == AffectedCone(testedManifest, diskVer)
       IN /\ cone /= {}
          /\ testRunner' = [active |-> TRUE, preSnap |-> diskVer, cone |-> cone]
    /\ UNCHANGED <<diskVer, testedManifest, provenGreen, fbDisk, fbIds, fbSnap>>

FinishTestAffectedPass ==
    /\ testRunner.active
    \* Chỉ những mô-đun trong cone KHÔNG bị sửa trộm giữa lúc test (diskVer == preSnap trên cả phụ thuộc) mới thực sự được chứng minh xanh!
    /\ LET unchangedSinceStart == \A m \in Modules : diskVer[m] = testRunner.preSnap[m]
       IN /\ provenGreen' = IF unchangedSinceStart THEN provenGreen \cup testRunner.cone ELSE provenGreen
          /\ testedManifest' =
                IF AllowMidTestToctouCommit THEN diskVer
                ELSE IF unchangedSinceStart THEN testRunner.preSnap
                ELSE testedManifest
    /\ testRunner' = [active |-> FALSE, preSnap |-> diskVer, cone |-> {}]
    /\ UNCHANGED <<diskVer, fbDisk, fbIds, fbSnap>>

\* --- 4. Ghi nhận song song vào FEEDBACK.jsonl ---
BeginUnlockedFeedbackAdd(w) ==
    /\ AllowUnlockedFeedbackWrite
    /\ ~fbSnap[w].reading
    /\ ~fbSnap[w].done
    /\ fbSnap' = [fbSnap EXCEPT ![w] = [reading |-> TRUE, seenDisk |-> fbDisk, nextId |-> Len(fbIds) + 1, done |-> FALSE]]
    /\ UNCHANGED <<diskVer, testedManifest, provenGreen, testRunner, fbDisk, fbIds>>

CommitUnlockedFeedbackAdd(w) ==
    /\ AllowUnlockedFeedbackWrite
    /\ fbSnap[w].reading
    \* Ghi đè tập bản ghi đã đọc từ trước (lost update) + cấp trùng ID!
    /\ fbDisk' = fbSnap[w].seenDisk \cup {w}
    /\ fbIds' = Append(fbIds, fbSnap[w].nextId)
    /\ fbSnap' = [fbSnap EXCEPT ![w] = [reading |-> FALSE, seenDisk |-> {}, nextId |-> 0, done |-> TRUE]]
    /\ UNCHANGED <<diskVer, testedManifest, provenGreen, testRunner>>

LockedFeedbackAdd(w) ==
    /\ ~AllowUnlockedFeedbackWrite
    /\ ~fbSnap[w].done
    /\ fbDisk' = fbDisk \cup {w}
    /\ fbIds' = Append(fbIds, Len(fbIds) + 1)
    /\ fbSnap' = [fbSnap EXCEPT ![w] = [reading |-> FALSE, seenDisk |-> {}, nextId |-> 0, done |-> TRUE]]
    /\ UNCHANGED <<diskVer, testedManifest, provenGreen, testRunner>>

Next ==
    \/ \E m \in Modules : EditModule(m)
    \/ BuildWithoutTest
    \/ StartTestAffected
    \/ FinishTestAffectedPass
    \/ \E w \in Writers : BeginUnlockedFeedbackAdd(w) \/ CommitUnlockedFeedbackAdd(w) \/ LockedFeedbackAdd(w)

\* ================= BẤT BIẾN AN TOÀN (SAFETY INVARIANTS) =================
\* 1. Nếu rust-test-cone thấy testedManifest == diskVer (tức là sẽ bỏ qua cargo test trong 0ms),
\*    thì 100% mô-đun trên đĩa BẮT BUỘC đã thực sự được chứng minh PASS cargo test ở phiên bản hiện tại!
InvTestedManifestSound ==
    (testedManifest = diskVer) => (provenGreen = Modules)

\* 2. Mọi luồng feedback đã hoàn tất ghi (done = TRUE) BẮT BUỘC không bao giờ bị luồng khác ghi đè làm mất trên đĩa.
InvNoLostFeedback ==
    \A w \in Writers : fbSnap[w].done => (w \in fbDisk)

\* 3. Mọi ID trong FEEDBACK.jsonl BẮT BUỘC duy nhất tuyệt đối (không trùng FB-YYYYMMDD-NN).
InvUniqueFeedbackIds ==
    \A i, j \in 1..Len(fbIds) : (i /= j) => (fbIds[i] /= fbIds[j])

====
