#!/usr/bin/env bash
# Property checks P1-P14 for fastmut v2; each guards a past regression or proven invariant.
# Usage: props.sh [--full]   |   Env: FASTMUT_HOME=<dir> tests another build (negative controls fail on v1).
set -uo pipefail
FULL=0; [[ ${1:-} == --full ]] && FULL=1
export MSBUILDDISABLENODEREUSE=1 DOTNET_CLI_TELEMETRY_OPTOUT=1
FM=${FASTMUT_HOME:-$HOME/.local/share/cogain-agent/fastmut}
export FASTMUT_HOME=$FM
DLL=$FM/bin/Release/net10.0/fastmut.dll
RUNNER=$FM/runner/bin/Release/net8.0/Runner.dll
export FASTMUT_RUNNER_DLL=$RUNNER
CM=$FM/cogain-mutate; [[ -x $CM ]] || CM=$HOME/.local/bin/cogain-mutate
REPO_ROOT=${COGAIN_CORE_ROOT:-$(git rev-parse --show-toplevel 2>/dev/null || echo "$HOME/cogain/cogain-core")}
B=$REPO_ROOT/backend
CIP=$B/src/BuildingBlocks/Infrastructure/Services/CodeIndexParser.cs
CIP_TT=$B/tests/BuildingBlocks.UnitTests/BuildingBlocks.UnitTests.csproj
ST=${FASTMUT_SELFTEST_DIR:-/tmp/fastmut/selftest}
ST_SUT=$ST/Sut/Sut.csproj; ST_FILE=$ST/Sut/Counter.cs; ST_TT=$ST/Tests/Tests.csproj
HRS=$REPO_ROOT/backend/src/Services/HR/HR.Services/Implement/HR/TimesheetClosing
HR_FILE=$HRS/TimesheetSnapshotPayloadQueries.cs
HR_READER=$HRS/TimesheetSnapshotReader.cs
HR_TT=$REPO_ROOT/backend/tests/HR.IntegrationTests/HR.IntegrationTests.csproj
REF=${FASTMUT_REF_JSON:-}

ROOT=$(mktemp -d "${TMPDIR:-/tmp}/fastmut-props.XXXX")
export FASTMUT_ROOT=$ROOT
cd "$ROOT" || exit 2
docker ps -aq --filter "label=org.testcontainers.session-id" 2>/dev/null | sort > tc-before.txt
BG=(); PASS=0; FAIL=0
ok(){ PASS=$((PASS+1)); echo "PASS $1 - $2"; }
bad(){ FAIL=$((FAIL+1)); echo "FAIL $1 - $2"; }
verdict(){ jq -c '[.runs[0].Rows[]|[.Id,.Status]]|sort' "$1" 2>/dev/null; }
busy_any(){ ls "$ROOT"/sock/*.busy >/dev/null 2>&1; }
busy_gone(){ for _ in $(seq 30); do busy_any || return 0; sleep 0.2; done; return 1; }
busy_wait(){ for _ in $(seq 120); do busy_any && return 0; sleep 0.25; done; return 1; }
tc_new_count(){
  docker ps -aq --filter "label=org.testcontainers.session-id" 2>/dev/null | sort > "$ROOT/tc-now.txt"
  comm -13 "$ROOT/tc-before.txt" "$ROOT/tc-now.txt" | wc -l
}
tc_new_cleanup(){
  docker ps -aq --filter "label=org.testcontainers.session-id" 2>/dev/null | sort > "$ROOT/tc-now.txt"
  for id in $(comm -13 "$ROOT/tc-before.txt" "$ROOT/tc-now.txt"); do docker rm -fv "$id" >/dev/null 2>&1; done
}

make_fx() {
  local d=$1; mkdir -p "$d/Sut" "$d/Tests"
  cat > "$d/Sut/Sut.csproj" <<'XML'
<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup><TargetFramework>net8.0</TargetFramework><ImplicitUsings>disable</ImplicitUsings><Nullable>disable</Nullable></PropertyGroup>
  <ItemGroup><EmbeddedResource Include="msg.txt" LogicalName="FxSut.msg.txt" /></ItemGroup>
</Project>
XML
  printf 'hello-embedded' > "$d/Sut/msg.txt"
  cat > "$d/Sut/Calc.cs" <<'CS'
using System.IO;
using System.Reflection;
public static class Calc
{
    public static int Add(int a, int b) => a + b;
    public static int Id(int x) => x;
    public static string ReadEmbedded()
    {
        using var s = Assembly.GetExecutingAssembly().GetManifestResourceStream("FxSut.msg.txt");
        if (s == null) return null;
        using var r = new StreamReader(s);
        return r.ReadToEnd();
    }
}
CS
  cat > "$d/Sut/Other.cs" <<'CS'
public static class Other { public static int Sub(int a, int b) => a - b; }
CS
  cat > "$d/Tests/Tests.csproj" <<'XML'
<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup><TargetFramework>net8.0</TargetFramework><IsPackable>false</IsPackable></PropertyGroup>
  <ItemGroup>
    <PackageReference Include="Microsoft.NET.Test.Sdk" Version="17.8.0" />
    <PackageReference Include="xunit" Version="2.6.6" />
    <PackageReference Include="xunit.runner.visualstudio" Version="2.5.6" />
    <ProjectReference Include="../Sut/Sut.csproj" />
  </ItemGroup>
</Project>
XML
  cat > "$d/Tests/AllTests.cs" <<'CS'
using Xunit;
public class AllTests
{
    [Fact] public void Add_works() => Assert.Equal(5, Calc.Add(2, 3));
    [Fact] public void Id_works() => Assert.Equal(7, Calc.Id(7));
    [Fact] public void Embedded_works() => Assert.Equal("hello-embedded", Calc.ReadEmbedded());
    [Fact] public void Sub_works() => Assert.Equal(2, Other.Sub(5, 3));
}
CS
  dotnet build "$d/Tests/Tests.csproj" -nodeReuse:false -v q >/dev/null 2>&1
}

cleanup(){
  for p in "${BG[@]}"; do kill -9 "$p" 2>/dev/null || true; done
  FASTMUT_FORCE=1 "$CM" "$CIP" --tests "$CIP_TT" --stop >/dev/null 2>&1 || true
  FASTMUT_FORCE=1 dotnet "$DLL" stop "$ST_SUT" "$ST_TT" >/dev/null 2>&1 || true
  [[ -d $ROOT/fx ]] && FASTMUT_FORCE=1 dotnet "$DLL" stop "$ROOT/fx/Sut/Sut.csproj" "$ROOT/fx/Tests/Tests.csproj" >/dev/null 2>&1 || true
  (( FULL )) && FASTMUT_FORCE=1 "$CM" "$HR_FILE" --tests "$HR_TT" --stop >/dev/null 2>&1 || true
  tc_new_cleanup
  cd /tmp || true
  [[ $ROOT == */fastmut-props.* ]] && rm -rf "$ROOT"
}
trap cleanup EXIT

echo "== P14 complexity budget (<= 1468 production LOC)"
loc=$(wc -l "$FM"/*.cs "$FM"/runner/*.cs "$FM"/cogain-mutate 2>/dev/null | awk '/total$/{print $1}')
if (( ${loc:-99999} <= 1468 )); then ok P14 "production LOC=$loc <= 1468 (cut from 2937)"; else bad P14 "production LOC=$loc > 1468"; fi

echo "== P1 fixture verdicts + P10 default DbReset=1 on non-DB projects"
dotnet "$DLL" "$ST_SUT" "$ST_FILE" "$ST_TT" --no-result-cache --json self.json > self.log 2>&1; rc=$?
if (( rc == 0 )) && jq -e '.runs[0].Counts | .Killed==5 and .Timeout==2 and (.Survived//0)==0' self.json >/dev/null 2>&1; then
  ok P1 "selftest rc=0 Killed=5 Timeout=2"; ok P10 "selftest passes with default DbReset=1"
else bad P1 "selftest rc=$rc $(jq -c '.runs[0].Counts' self.json 2>/dev/null)"; bad P10 "selftest failed rc=$rc"; fi
"$CM" "$CIP" --tests "$CIP_TT" --no-result-cache --json cip.json > cip.log 2>&1; rc=$?
if (( rc == 0 )) && jq -e '.runs[0] | .Counts.Killed==45 and .Counts.Survived==11 and .Counts.NoCoverage==4 and .Counts.CompileError==22 and .Counts.Ignored==6 and .Score==75' cip.json >/dev/null 2>&1; then
  ok P1 "CodeIndexParser rc=0 45/11/4/22/6 score 75"
else bad P1 "CodeIndexParser rc=$rc $(jq -c '.runs[0]|[.Counts,.Score]' cip.json 2>/dev/null)"; fi

echo "== P9 consecutive warm runs match with 0 InfraError"
"$CM" "$CIP" --tests "$CIP_TT" --no-result-cache --json cip-w.json > cip-w.log 2>&1; rcW=$?
if (( rcW == 0 )) && grep -q 'warm: hit=True' cip-w.log && [[ $(jq -r '.runs[0].Counts.InfraError//0' cip-w.json) == 0 && $(verdict cip-w.json) == "$(verdict cip.json)" ]]; then
  ok P9 "warm hit=True, InfraError=0, verdict exact"
else bad P9 "rcW=$rcW warm=$(grep -o 'warm: hit=[A-Za-z]*' cip-w.log) infra=$(jq -r '.runs[0].Counts.InfraError//0' cip-w.json 2>/dev/null)"; fi

echo "== P3 server handles >=50 UnitTest mutants & equals --isolate"
srv_cnt=$(grep -oE 'server [0-9]+ mutants' cip-w.log | awk '{print $2}' | head -1)
dotnet "$DLL" "$ST_SUT" "$ST_FILE" "$ST_TT" --isolate --no-result-cache --json self-iso.json > self-iso.log 2>&1; rcSI=$?
"$CM" "$CIP" --tests "$CIP_TT" --isolate --no-result-cache --json cip-iso.json > cip-iso.log 2>&1; rcCI=$?
if (( rcSI == 0 && rcCI == 0 && ${srv_cnt:-0} >= 50 )) && [[ $(verdict self-iso.json) == "$(verdict self.json)" && $(verdict cip-iso.json) == "$(verdict cip.json)" ]]; then
  ok P3 "CIP server=$srv_cnt (>=50), selftest+CIP isolate==server"
else bad P3 "rcSI=$rcSI rcCI=$rcCI srv_cnt=${srv_cnt:-0}"; fi

echo "== P4 worker count determinism"
FASTMUT_MAX_WORKERS=1 "$CM" "$CIP" --tests "$CIP_TT" --no-result-cache --json cipA.json > cipA.log 2>&1; rcA=$?
FASTMUT_MAX_WORKERS=6 "$CM" "$CIP" --tests "$CIP_TT" --no-result-cache --json cipB.json > cipB.log 2>&1; rcB=$?
if (( rcA == 0 && rcB == 0 )) && [[ $(verdict cipA.json) == "$(verdict cipB.json)" ]]; then
  ok P4 "MAX_WORKERS=1 == MAX_WORKERS=6"
else bad P4 "rcA=$rcA rcB=$rcB"; fi

echo "== P2 EmbeddedResource + P11 warm edit & file switch + P12 0-mutant method soundness"
if make_fx "$ROOT/fx"; then
  FX_S=$ROOT/fx/Sut/Sut.csproj; FX_C=$ROOT/fx/Sut/Calc.cs; FX_O=$ROOT/fx/Sut/Other.cs; FX_T=$ROOT/fx/Tests/Tests.csproj
  dotnet "$DLL" "$FX_S" "$FX_C" "$FX_T" --no-result-cache --json fx1.json > fx1.log 2>&1; rc1=$?
  # P2: embedded resource mutant (== null -> != null, return null) killed, baseline passes
  if (( rc1 == 0 )) && jq -e '.runs[0].Counts.Killed >= 2 and (.runs[0].Counts.Survived//0) == 0' fx1.json >/dev/null 2>&1; then
    ok P2 "EmbeddedResource preserved under EnC (rc=0, all killed)"
  else bad P2 "rc1=$rc1 $(jq -c '.runs[0].Counts' fx1.json 2>/dev/null) $(tail -n2 fx1.log)"; fi
  # P11 + P12: edit Id(x)=>x (0 mutants in v1) to Id(x)=>x+1-1 (baseline=x, killable mutant x+1+1 in v2), then switch to Other.cs
  sed 's/public static int Id(int x) => x;/public static int Id(int x) => x + 1 - 1;/' "$FX_C" > "$ROOT/fx-edit.cs"
  dotnet "$DLL" "$FX_S" "$FX_C" "$FX_T" --source-override "$FX_C=$ROOT/fx-edit.cs" --no-result-cache --json fx2.json > fx2.log 2>&1; rc2=$?
  dotnet "$DLL" "$FX_S" "$FX_C" "$FX_T" --source-override "$FX_C=$ROOT/fx-edit.cs" --no-daemon --full-coverage --no-result-cache --json fx2-ora.json > fx2-ora.log 2>&1; rc2o=$?
  dotnet "$DLL" "$FX_S" "$FX_O" "$FX_T" --no-result-cache --json fx3.json > fx3.log 2>&1; rc3=$?
  if (( rc2 == 0 && rc3 == 0 )) && grep -q 'warm: hit=True' fx2.log && grep -q 'warm: hit=True' fx3.log && [[ $(verdict fx2.json) == "$(verdict fx2-ora.json)" ]]; then
    ok P11 "warm: hit=True on both code edit and file switch, verdict==oracle"
  else bad P11 "rc2=$rc2 rc3=$rc3 w2=$(grep -o 'warm: hit=[A-Za-z]*' fx2.log) w3=$(grep -o 'warm: hit=[A-Za-z]*' fx3.log)"; fi
  # Static .cctor mutant soundness on warm edit (regression guard for CodeIndexParser #0 PlaceholderRegex)
  sed 's/var cursor = 0;/var cursor = 0 + 0;/' "$CIP" > "$ROOT/cip-edit.cs"
  "$CM" "$CIP" --tests "$CIP_TT" --no-result-cache --json cip-s0.json > cip-s0.log 2>&1
  "$CM" "$CIP" --tests "$CIP_TT" --source-override "$ROOT/cip-edit.cs" --no-result-cache --json cip-se.json > cip-se.log 2>&1
  "$CM" "$CIP" --tests "$CIP_TT" --source-override "$ROOT/cip-edit.cs" --no-daemon --full-coverage --no-result-cache --json cip-so.json > cip-so.log 2>&1
  if grep -q 'warm: hit=True' cip-se.log && [[ $(verdict cip-se.json) == "$(verdict cip-so.json)" ]]; then
    ok P11 "CIP warm edit preserves static .cctor mutant (#0 Killed == full-coverage oracle)"
  else bad P11 "CIP warm edit static mismatch: $(diff <(verdict cip-se.json) <(verdict cip-so.json) | head -n 4)"; fi
  nc_id=$(jq -r '[.runs[0].Rows[]|select(.Line==6 and .Status=="NoCoverage")]|length' fx2.json 2>/dev/null)
  k_id=$(jq -r '[.runs[0].Rows[]|select(.Line==6 and .Status=="Killed")]|length' fx2.json 2>/dev/null)
  if (( rc2 == 0 && rc2o == 0 && ${nc_id:-9} == 0 && ${k_id:-0} >= 1 )) && [[ $(verdict fx2.json) == "$(verdict fx2-ora.json)" ]]; then
    ok P12 "0-mutant method Id() gained mutant -> Killed=$k_id, NoCoverage=0 (==full-coverage)"
  else bad P12 "rc2=$rc2 nc_id=$nc_id k_id=$k_id"; fi
else bad P2 "fixture build failed"; bad P11 "fixture build failed"; bad P12 "fixture build failed"; fi

echo "== P8 --stop refuses while busy; --force waits then stops"
dotnet "$DLL" "$ST_SUT" "$ST_FILE" "$ST_TT" --no-result-cache --json p8.json > p8.log 2>&1 & W8=$!; BG+=("$W8")
if busy_wait; then
  timeout 10 dotnet "$DLL" stop "$ST_SUT" "$ST_TT" > p8-ref.log 2>&1; rc=$?
  if (( rc == 1 )) && grep -q 'đang phục vụ .*Counter.cs từ [0-9:]*; dùng --force' p8-ref.log; then
    ok P8 "--stop refused rc=1 while busy"
  else bad P8 "--stop rc=$rc: $(tr -d '\n' < p8-ref.log | cut -c1-140)"; fi
  timeout 60 env FASTMUT_FORCE=1 dotnet "$DLL" stop "$ST_SUT" "$ST_TT" > p8-f.log 2>&1; rcF=$?
  wait "$W8"; rc8=$?
  if (( rcF == 0 && rc8 == 0 )) && grep -q 'daemon stopped' p8-f.log; then ok P8 "--stop --force rc=0 after request finished"
  else bad P8 "--force rc=$rcF run rc=$rc8"; fi
else bad P8 "no busy marker"; wait "$W8"; fi

echo "== P5 killing client cancels run; busy clears quickly; next run not queued"
dotnet "$DLL" "$ST_SUT" "$ST_FILE" "$ST_TT" --no-result-cache --json p5a.json > p5a.log 2>&1 & W5=$!; BG+=("$W5")
if busy_wait; then
  sleep 1; kill -9 "$W5" 2>/dev/null; wait "$W5" 2>/dev/null
  if busy_gone; then
    timeout 60 dotnet "$DLL" "$ST_SUT" "$ST_FILE" "$ST_TT" --no-result-cache --json p5b.json > p5b.log 2>&1; rc=$?
    if (( rc == 0 )) && ! grep -q 'daemon bận' p5b.log; then ok P5 "busy cleared <=6s after kill; next run rc=0, not queued"
    else bad P5 "rc=$rc queued=$(grep -c 'daemon bận' p5b.log)"; fi
  else bad P5 "busy marker stuck >6s after kill"; fi
else bad P5 "no busy marker"; wait "$W5"; fi

echo "== P6 changed dll gives new socket stamp"
H=$ROOT/home; mkdir -p "$H/runner"; cp -a "$FM/bin" "$H/"; cp -a "$FM/runner/bin" "$H/runner/"
FASTMUT_HOME=$H "$CM" "$CIP" --tests "$CIP_TT" --no-result-cache --json p6a.json > p6a.log 2>&1; rcA=$?
sA=$(ls "$ROOT"/sock/*.sock 2>/dev/null | sort); sleep 1; touch "$H/bin/Release/net10.0/fastmut.dll"
FASTMUT_HOME=$H "$CM" "$CIP" --tests "$CIP_TT" --no-result-cache --json p6b.json > p6b.log 2>&1; rcB=$?
sB=$(ls "$ROOT"/sock/*.sock 2>/dev/null | sort); new=$(comm -13 <(echo "$sA") <(echo "$sB") | wc -l)
if (( rcA == 0 && rcB == 0 && new >= 1 )); then ok P6 "touched dll created $new new socket stamp(s)"
else bad P6 "rcA=$rcA rcB=$rcB new=$new"; fi

echo "== P7 real-time streaming progress & concurrent busy notice"
st=$(date +%s)
( dotnet "$DLL" "$ST_SUT" "$ST_FILE" "$ST_TT" --no-result-cache --json p7a.json 2>&1 | while IFS= read -r l; do printf '%s %s\n' "$(date +%s)" "$l"; done > p7a.log ) & W7=$!; BG+=("$W7")
if busy_wait; then
  t2=$(date +%s.%N)
  dotnet "$DLL" "$ST_SUT" "$ST_FILE" "$ST_TT" --no-result-cache --json p7b.json > p7b.log 2>&1 & W7b=$!; BG+=("$W7b")
  for _ in $(seq 12); do grep -q 'daemon bận' p7b.log 2>/dev/null && break; sleep 0.25; done
  t3=$(date +%s.%N)
  wait "$W7"; r7=$?; wait "$W7b"; r7b=$?
  gap=$(awk -v s="$st" '/tiến độ/{if(prev=="")prev=s; if($1-prev>m)m=$1-prev; prev=$1} END{print m+0}' p7a.log)
  spread=$(awk '/tiến độ/{if(lo=="")lo=$1;hi=$1} END{print (hi-lo)+0}' p7a.log)
  prog=$(grep -c 'tiến độ' p7a.log)
  if (( r7 == 0 && r7b == 0 && prog >= 2 && spread >= 3 )) && grep -q 'daemon bận' p7b.log && awk "BEGIN{exit !(($t3-$t2)<=3 && $gap<=9)}"; then
    ok P7 "streamed $prog lines over ${spread}s (max gap ${gap}s), busy notice <=3s"
  else bad P7 "r7=$r7 r7b=$r7b prog=$prog spread=${spread}s gap=${gap}s busy=$(grep -c 'daemon bận' p7b.log)"; fi
else bad P7 "no busy marker"; wait "$W7"; fi

if (( FULL )); then
  echo "== P13 HR SIGKILL cleanup, 0-container warm edit + switch, immediate --stop, P14 <=15s SLA"
  "$CM" "$HR_FILE" --tests "$HR_TT" --no-result-cache --json hrA.json > hrA.log 2>&1 & W13=$!; BG+=("$W13")
  found=0
  for _ in $(seq 240); do
    sleep 0.5; (( $(tc_new_count) > 0 )) && { found=1; break; }
  done
  if (( found )); then
    for c in $(pgrep -P "$W13" 2>/dev/null); do kill -9 "$c" 2>/dev/null || true; done
    kill -9 "$W13" 2>/dev/null || true; wait "$W13" 2>/dev/null || true
    left=1; for _ in $(seq 60); do left=$(tc_new_count); (( left == 0 )) && break; sleep 0.5; done
    if (( left == 0 )); then ok P13 "HR SIGKILL left 0 containers within 30s"; else bad P13 "HR SIGKILL left $left containers"; fi
  else bad P13 "no HR container appeared"; wait "$W13" || true; fi
  busy_gone; tc_new_cleanup
  "$CM" "$HR_FILE" --tests "$HR_TT" --no-result-cache --json hrC.json > hrC.log 2>&1; rcC=$?
  c_after_cold=$(tc_new_count)
  cp "$HR_FILE" "$ROOT/hr-kpi-edit.cs"; printf '\n// p13 edit\n' >> "$ROOT/hr-kpi-edit.cs"
  t0=$(date +%s.%N); "$CM" "$HR_FILE" --tests "$HR_TT" --source-override "$ROOT/hr-kpi-edit.cs" --no-result-cache --json hrE.json > hrE.log 2>&1; rcE=$?; t1=$(date +%s.%N)
  wallE=$(awk "BEGIN{printf \"%.2f\", $t1-$t0}")
  c_after_edit=$(tc_new_count)
  HR_SUT=${COGAIN_CORE_ROOT:-$HOME/cogain/cogain-core}/backend/src/Services/HR/HR.Services/HR.Services.csproj
  dotnet "$DLL" "$HR_SUT" "$HR_READER" "$HR_TT" --lines 1-1 --no-result-cache --json hrR.json > hrR.log 2>&1; rcR=$?
  c_after_sw=$(tc_new_count)
  "$CM" "$HR_FILE" --tests "$HR_TT" --stop > hr-stop.log 2>&1; rcS=$?
  c_after_stop=$(tc_new_count)
  sids_left=$(ls "$ROOT"/tc-sessions/*.sid 2>/dev/null | wc -l)
  if (( rcC == 0 && rcE == 0 && rcR == 0 && rcS == 0 && c_after_cold == 1 && c_after_edit == 1 && c_after_sw == 1 && c_after_stop == 0 && sids_left == 0 )) &&
     grep -q 'warm: hit=True' hrE.log && grep -q 'warm: hit=True' hrR.log && [[ -z $REF || ( -f $REF && $(verdict hrC.json) == "$(verdict "$REF")" && $(verdict hrE.json) == "$(verdict "$REF")" ) ]]; then
    ok P13 "1 container served cold+edit+switch; immediate --stop left 0 containers & 0 sids"
  else bad P13 "rc=$rcC/$rcE/$rcR/$rcS cnt=$c_after_cold/$c_after_edit/$c_after_sw/$c_after_stop sids=$sids_left"; fi
  if (( rcE == 0 )) && awk "BEGIN{exit !($wallE <= 15.0)}"; then ok P14 "HR warm-edit wall ${wallE}s <= 15.0s SLA"
  else bad P14 "HR warm-edit wall ${wallE}s > 15.0s SLA"; fi
fi

echo "props: $PASS pass, $FAIL fail"
(( FAIL == 0 ))
