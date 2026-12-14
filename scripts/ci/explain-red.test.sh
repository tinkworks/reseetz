#!/usr/bin/env bash
# Test for explain-red.sh, with no network: a throwaway main of five commits (c0 green, then the
# merges m1..m4, m4 red), a fake `gh` that answers from saved JSON, a fake `cargo`, and stand-in
# checks. One case for each way it decides: something outside changed, the check can't run at the
# green commit (other tests fail, exit 127, a crate added in the range, a build error), the failure
# doesn't reproduce, the first failing merge, a job it doesn't rerun (another host, services: the one
# merge, the merge that added the test), the environment it copies from the workflow (and the real
# ci.yml's jobs it reruns or not), no green run, why the pull request was green
# (never ran the workflow, skipped the job, failed and merged anyway, older main, nothing changed
# underneath, no pull request), and the runs it refuses or can't finish.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
# `no` runs in $(...) subshells too: the file keeps the verdict.
no() {
  echo "FAIL: $*" >&2
  : >"$tmp/failed"
}

# gh: the first argument after `api` that isn't a flag is the path; the first line of
# $FAKE/routes whose glob matches it names the answer. Anything else is a 404.
mkdir "$tmp/bin"
cat >"$tmp/bin/gh" <<'EOF'
#!/usr/bin/env bash
shift
while [[ "$1" == --* ]]; do shift; done
while read -r glob file; do
  # shellcheck disable=SC2053
  if [[ "$1" == $glob ]]; then exec cat "$FAKE/$file"; fi
done <"$FAKE/routes"
echo "gh: HTTP 404 $1" >&2
exit 1
EOF
chmod +x "$tmp/bin/gh"
# cargo nextest run ... -p <crate>...: no crate (crates/<crate> absent) is cargo's own error, exit
# 101; CARGO_BROKEN is a build error; a bad state fails wanted_test. Each call logs its PBT_SEED.
cat >"$tmp/bin/cargo" <<'EOF'
#!/usr/bin/env bash
echo "seed=${PBT_SEED:-unset}" >>"$FAKE/cargo"
if [[ -n "${CARGO_BROKEN:-}" ]]; then echo "error[E0425]: cannot find value 'x' in this scope"; exit 101; fi
while (($#)); do
  if [[ "$1" == -p && ! -e "crates/$2" ]]; then
    echo "error: package ID specification '$2' did not match any packages"
    exit 101
  fi
  shift
done
if grep -q bad state; then echo "        FAIL [   0.010s] (1/1) demo::e2e wanted_test"; exit 100; fi
EOF
chmod +x "$tmp/bin/cargo"
export PATH="$tmp/bin:$PATH" FAKE=$tmp REPO=o/r EXPLAIN_RED_HOST=linux
unset EXPLAIN_RED_DIR EXPLAIN_RED_CHECK

# Main: state says ok until m3 makes it bad; m2 writes line 2 of src/lib.rs; m3 adds the test.
repo=$tmp/repo
git init -q -b main "$repo"
cd "$repo"
# Its own origin: explain-red.sh fetches origin/main and explains only commits on it.
git remote add origin "$repo"
git config user.email t@example.com
git config user.name t
commit() {
  GIT_AUTHOR_DATE=$2 GIT_COMMITTER_DATE=$2 git commit -qam "$1"
  git rev-parse HEAD
}
mkdir -p src .github/workflows
echo ok >state
# The workflow as the red commit has it: `test` copies PBT_SEED, `integration` needs services.
cat >.github/workflows/ci.yml <<'EOF'
on: push
env:
  CARGO_TERM_COLOR: always
jobs:
  test:
    runs-on: ubuntu-latest
    steps:
      - id: changes
        run: scripts/ci/changes.sh
        env:
          EVENT: push
      - run: cargo nextest run --locked
        env:
          PBT_SEED: "42" # fixed
          RELEASE: ${{ steps.changes.outputs.release }}
  integration:
    runs-on: ubuntu-latest
    services:
      postgres:
        image: postgres
EOF
printf 'fn a() {}\n\n' >src/lib.rs
git add -A
c0=$(GIT_AUTHOR_DATE=2026-12-01T00:00:00Z GIT_COMMITTER_DATE=2026-12-01T00:00:00Z git commit -qm "base" && git rev-parse HEAD)
echo one >one && git add one
m1=$(commit "one (#1)" 2026-12-02T00:00:00Z)
printf 'fn a() {}\nlet x = env!("X");\n' >src/lib.rs
m2=$(commit "two (#2)" 2026-12-03T00:00:00Z)
echo bad >state
# The crate the failed test is in is new too: cargo can't find it before m3.
printf '#[test]\nfn wanted_test() {}\n' >src/test.rs && mkdir -p crates/demo && : >crates/demo/Cargo.toml
git add src/test.rs crates
m3=$(commit "three (#3)" 2026-12-04T00:00:00Z)
echo four >one
m4=$(commit "four (#4)" 2026-12-05T00:00:00Z)
git checkout -q -b side
echo side >one
side=$(commit "side" 2026-12-05T00:00:00Z)
git checkout -q main

j=$tmp/json
mkdir "$j"
cat >"$j/run" <<EOF
{"name": "CI", "workflow_id": 7, "head_sha": "$m4", "created_at": "2026-12-05T01:00:00Z", "event": "push",
 "head_branch": "main", "head_repository": {"full_name": "o/r"}, "path": ".github/workflows/ci.yml"}
EOF
sed 's/"push"/"pull_request"/; s#"o/r"#"fork/r"#' "$j/run" >"$j/run-pr"
sed "s/$m4/$side/" "$j/run" >"$j/run-side"
# `ci` only sums up the others, so it is dropped.
cat >"$j/jobs" <<'EOF'
{"jobs": [
  {"id": 11, "name": "test", "conclusion": "failure", "labels": ["ubuntu-latest"],
   "steps": [{"name": "Set up", "conclusion": "success"}, {"name": "Run cargo nextest run", "conclusion": "failure"}]},
  {"id": 12, "name": "ci", "conclusion": "failure", "labels": [],
   "steps": [{"name": "Run scripts/ci/result.sh", "conclusion": "failure"}]},
  {"id": 13, "name": "lint", "conclusion": "success", "labels": [], "steps": []}
]}
EOF
sed 's/"test", "conclusion"/"test (windows)", "conclusion"/; s/ubuntu-latest/windows-latest/' "$j/jobs" >"$j/jobs-windows"
sed 's/"test", "conclusion"/"integration", "conclusion"/' "$j/jobs" >"$j/jobs-integration"
cat >"$j/log" <<'EOF'
2026-12-05T01:02:00.0000000Z   TRY 1 FAIL [   0.010s] (1/9) demo::e2e wanted_test
2026-12-05T01:02:00.0000000Z     thread 'wanted_test' (12) panicked at src/test.rs:2:1:
2026-12-05T01:02:00.0000000Z     banned: ["/home/runner/work/r/r/demo/../src/lib.rs:2"]
EOF
# Green runs, newest first: one after the red run and one at a commit not on main are skipped.
cat >"$j/runs" <<EOF
{"workflow_runs": [
  {"id": 102, "head_sha": "$m4", "created_at": "2026-12-06T00:00:00Z"},
  {"id": 101, "head_sha": "ffffffffffffffffffffffffffffffffffffffff", "created_at": "2026-12-04T12:00:00Z"},
  {"id": 100, "head_sha": "$c0", "created_at": "2026-12-01T01:00:00Z"}
]}
EOF
echo "{\"workflow_runs\": [{\"id\": 103, \"head_sha\": \"$m3\", \"created_at\": \"2026-12-04T01:00:00Z\"}]}" >"$j/runs-m3"
echo "{\"workflow_runs\": [{\"id\": 102, \"head_sha\": \"$m4\", \"created_at\": \"2026-12-06T00:00:00Z\"}]}" >"$j/runs-none"
echo '[{"number": 3, "head": {"sha": "aaaa"}}]' >"$j/pulls"
echo '[]' >"$j/no-pulls"
echo '{"workflow_runs": [{"id": 300, "name": "CI", "event": "pull_request", "created_at": "2026-12-02T12:00:00Z"},
  {"id": 299, "name": "CI", "event": "pull_request", "created_at": "2026-12-02T06:00:00Z"}]}' >"$j/pr-runs"
echo '{"workflow_runs": [{"id": 301, "name": "Miri", "event": "pull_request", "created_at": "2026-12-02T12:00:00Z"}]}' >"$j/pr-runs-other"
echo '{"jobs": [{"name": "test", "conclusion": "success"}]}' >"$j/pr-jobs"
echo '{"jobs": [{"name": "test", "conclusion": "skipped"}]}' >"$j/pr-jobs-skipped"
echo '{"jobs": [{"name": "test", "conclusion": "failure"}]}' >"$j/pr-jobs-failed"
# A run that started after m2 landed: it tested on the main it merged onto.
echo '{"workflow_runs": [{"id": 300, "name": "CI", "event": "pull_request", "created_at": "2026-12-03T12:00:00Z"}]}' >"$j/pr-runs-late"

# routes [<glob> <file>]...: the default answers, after any given first.
routes() {
  {
    while (($#)); do echo "$1 json/$2"; shift 2; done
    cat <<EOF
repos/o/r/actions/runs/1 json/run
repos/o/r/actions/runs/1/jobs* json/jobs
repos/o/r/actions/jobs/11/logs json/log
repos/o/r/actions/workflows/7/runs* json/runs
repos/o/r/commits/$m3/pulls json/pulls
repos/o/r/actions/runs?head_sha=aaaa* json/pr-runs
repos/o/r/actions/runs/300/jobs* json/pr-jobs
EOF
  } >"$tmp/routes"
}

# explain [env...]: the report, with the checks it ran counted in $tmp/ran.
explain() {
  : >"$tmp/ran"
  env "$@" "$here/explain-red.sh" 1 2>"$tmp/err" || { no "exit $?: $(cat "$tmp/err")"; }
}
# explain_fails [env...]: the report of a run it refuses or can't finish (it must exit non-zero).
explain_fails() {
  : >"$tmp/ran"
  if env "$@" "$here/explain-red.sh" 1 2>"$tmp/err"; then no "exit 0, want a failure"; fi
}
has() { grep -qF -- "$2" <<<"$1" || no "$3: no '$2' in:"$'\n'"$1"; }
hasnt() { ! grep -qF -- "$2" <<<"$1" || no "$3: '$2' in:"$'\n'"$1"; }
ran() { [[ "$(wc -l <"$tmp/ran" | tr -d ' ')" == "$1" ]] || no "$2: ran $(wc -l <"$tmp/ran") checks, want $1"; }
s() { git rev-parse --short=9 "$1"; }
COUNT='echo >>"$FAKE/ran"; '

# Bisect: m3 is the first merge whose state is bad, found in 2 + log2(4) runs at most.
routes
out=$(explain EXPLAIN_RED_CHECK="$COUNT"'! grep -q bad state')
has "$out" "Last green: $(s "$c0") base ([run 100]" "green run"
has "$out" "Merges since: 4." "range"
has "$out" "job \`test\`, step \`Run cargo nextest run\`, tests: wanted_test" "failed job"
hasnt "$out" 'job `ci`' "the summary job"
has "$out" "It passes at $(s "$c0")." "step 1"
has "$out" "The first failing merge: **$(s "$m3") three (#3)**" "bisect"
ran 4 "bisect"
# Why green: the PR's last run (12-02T12, base m1) never saw m2, which wrote the line it names.
has "$out" "The failed test \`wanted_test\` is new in this merge." "new test"
has "$out" "#3's last CI run ([300]" "PR run"
has "$out" "tested it on main at $(s "$m1")" "PR base"
has "$out" "**$(s "$m2") two (#2)**: wrote src/lib.rs:2, where the failure points" "interacting merge"
has "$out" "<!-- explain-red verdict: CI culprit $m3 -->" "verdict marker"
[[ $(git worktree list | wc -l) -eq 1 ]] || no "work tree left behind: $(git worktree list)"

# The checks run without the token, which `gh` still gets.
out=$(explain GH_TOKEN=secret EXPLAIN_RED_CHECK='[[ -z "${GH_TOKEN:-}${GITHUB_TOKEN:-}" ]] || exit 3; ! grep -q bad state')
has "$out" "The first failing merge: **$(s "$m3")" "no token in checks"

# A check that isn't there at the green commit (exit 127) counts as passing there, and at the
# merges before it came in: m3 adds src/test.rs and makes state bad.
out=$(explain EXPLAIN_RED_CHECK="$COUNT"'[[ -e src/test.rs ]] || exit 127; ! grep -q bad state')
has "$out" "It can't run at $(s "$c0")" "127 at green"
hasnt "$out" "something outside" "127 at green"
has "$out" "The first failing merge: **$(s "$m3") three (#3)**" "127 at green, bisect"
ran 4 "127 at green"
# ... and when it can't run at the red commit either: no verdict.
out=$(explain EXPLAIN_RED_CHECK='exit 127')
has "$out" "can't run at the red commit" "127 at red"
hasnt "$out" "something outside" "127 at red"
hasnt "$out" "The first failing merge: **" "127 at red"

# The derived nextest run, through the fake cargo: the failed test's crate came in with m3, so at
# the green commit cargo doesn't find it (exit 101). That is can't-run, not something outside: it
# bisects to m3. Every run gets the workflow's PBT_SEED.
: >"$tmp/cargo"
out=$(explain)
has "$out" "It can't run at $(s "$c0")" "new crate at green"
hasnt "$out" "something outside" "new crate at green"
has "$out" "The first failing merge: **$(s "$m3") three (#3)**" "new crate, bisect"
has "$out" "export PBT_SEED=42; cargo nextest run" "seed in the check"
grep -q 'seed=42' "$tmp/cargo" || no "cargo didn't get PBT_SEED=42"
! grep -q 'seed=unset' "$tmp/cargo" || no "a cargo run without PBT_SEED"
# A build error everywhere: can't run at green nor at red, so no verdict at all.
out=$(explain CARGO_BROKEN=1)
has "$out" "can't run at the red commit" "build error"
hasnt "$out" "something outside" "build error"
hasnt "$out" "doesn't reproduce" "build error"
hasnt "$out" "The first failing merge: **" "build error"

# A work tree it can't check out in stops it, and the report says why.
mkdir "$tmp/broken" && : >"$tmp/broken/.git"
out=$(explain_fails EXPLAIN_RED_DIR="$tmp/broken" EXPLAIN_RED_CHECK='true')
has "$out" "**explain-red failed**: can't check out $(s "$c0")" "checkout fails"
hasnt "$out" "It passes at" "checkout fails"

# Refused: a pull request's run (a fork's branch can be called main), or a commit not on main.
routes "repos/o/r/actions/runs/1" run-pr
out=$(explain_fails EXPLAIN_RED_CHECK="$COUNT"'true')
has "$out" "**explain-red failed**: refused: run 1 is a pull_request of fork/r:main" "pull request run"
ran 0 "pull request run"
routes "repos/o/r/actions/runs/1" run-side
out=$(explain_fails EXPLAIN_RED_CHECK="$COUNT"'true')
has "$out" "**explain-red failed**: refused: the run's commit $side is not on origin/main" "side commit"
ran 0 "side commit"

# No green run at an ancestor: nothing to compare with.
routes "repos/o/r/actions/workflows/7/runs*" runs-none
out=$(explain EXPLAIN_RED_CHECK="$COUNT"'true')
has "$out" "No earlier green run of CI on main" "no green"
ran 0 "no green"

# The pull request's own run of the job failed, and it merged anyway.
routes "repos/o/r/actions/runs/300/jobs*" pr-jobs-failed
out=$(explain EXPLAIN_RED_CHECK='! grep -q bad state')
has "$out" "#3's own run of \`test\` ended failure, and it merged anyway" "merged anyway"

# Its run started after m2 landed: it tested on the main it merged onto.
routes "repos/o/r/actions/runs?head_sha=aaaa*" pr-runs-late
out=$(explain EXPLAIN_RED_CHECK='! grep -q bad state')
has "$out" "tested it on $(s "$m2"), the main it merged onto: nothing changed underneath it" "nothing underneath"
routes

# Something outside changed: the check fails at the green commit too; nothing else runs.
out=$(explain EXPLAIN_RED_CHECK="$COUNT"'echo "error[vulnerability]: new advisory"; exit 1')
has "$out" "**something outside the repository changed**" "outside"
has "$out" "error[vulnerability]: new advisory" "outside excerpt"
hasnt "$out" "### 2." "outside stops"
ran 1 "outside"

# A test run failing at green in other tests than main's can't run there: no verdict.
out=$(explain EXPLAIN_RED_CHECK="$COUNT"'echo "  FAIL [   0.010s] demo::e2e other_test"; exit 1')
has "$out" "not in the tests that failed on main" "other tests"
hasnt "$out" "something outside" "other tests"

# Doesn't reproduce: passes at green and at the red commit.
out=$(explain EXPLAIN_RED_CHECK="$COUNT"'true')
has "$out" "**the failure doesn't reproduce**" "flaky"
has "$out" "banned:" "flaky shows main's failure"
ran 2 "flaky"

# Never ran the workflow on the pull request.
routes "repos/o/r/actions/runs?head_sha=aaaa*" pr-runs-other
out=$(explain EXPLAIN_RED_CHECK='! grep -q bad state')
has "$out" "#3 never ran CI: its checks were Miri." "workflow not run"

# Ran the workflow, skipped the job.
routes "repos/o/r/actions/runs/300/jobs*" pr-jobs-skipped
out=$(explain EXPLAIN_RED_CHECK='! grep -q bad state')
has "$out" "didn't run \`test\` (skipped)" "job skipped"

# Pushed, no pull request.
routes "repos/o/r/commits/$m3/pulls" no-pulls
out=$(explain EXPLAIN_RED_CHECK='! grep -q bad state')
has "$out" "came from no pull request" "pushed"

# A Windows job can't run here: the merge that added the failed test, no check run.
routes "repos/o/r/actions/runs/1/jobs*" jobs-windows
out=$(explain EXPLAIN_RED_CHECK="$COUNT"'false')
has "$out" "Inferred, not rerun: \`test (windows)\`: it needs windows." "other host"
has "$out" "Inferred from the history: $(s "$m3") three (#3) (added the failed test \`wanted_test\`)" "other host culprit"
has "$out" "scripts/ci/dispatch.sh ci <job> <sha>" "other host dispatch"
ran 0 "other host"
# On a Windows host it still isn't one of the jobs it reruns.
out=$(explain EXPLAIN_RED_HOST=windows EXPLAIN_RED_CHECK="$COUNT"'! grep -q bad state')
has "$out" "Inferred, not rerun: \`test (windows)\`: explain-red doesn't rerun ci/test (windows)." "same host"
ran 0 "same host"
# A job with services isn't rerun, so never called flaky: inferred.
routes "repos/o/r/actions/runs/1/jobs*" jobs-integration
out=$(explain EXPLAIN_RED_CHECK="$COUNT"'true')
has "$out" "Inferred, not rerun: \`integration\`: explain-red doesn't rerun ci/integration." "integration"
has "$out" "Inferred from the history: $(s "$m3") three (#3)" "integration culprit"
hasnt "$out" "doesn't reproduce" "integration"
ran 0 "integration"
# One merge since the last green run (at m3): that one, inferred.
routes "repos/o/r/actions/runs/1/jobs*" jobs-windows "repos/o/r/actions/workflows/7/runs*" runs-m3
out=$(explain EXPLAIN_RED_CHECK="$COUNT"'false')
has "$out" "Merges since: 1." "one merge"
has "$out" "Inferred from the history: $(s "$m4") four (#4) (the only merge in the range)" "one merge culprit"
ran 0 "one merge"

# The check for a failed job, from its log or its step.
cmd() { "$here/explain-red.sh" command "$1" "$2" "$3"; }
want() { [[ "$2" == "$3" ]] || no "$1: want [$3], got [$2]"; }
want nextest "$(cmd test "Run filter=()" "$j/log")" \
  "cargo nextest run --locked --cargo-profile ci --profile ci --no-tests=pass -p demo -E '(binary_id(demo::e2e) & test(=wanted_test))'"
printf '%s\n' "  FAIL [   0.2s] reseetz-core clock::tests::a" "  FAIL [   0.1s] (2/3) reseetz::e2e b" >"$tmp/two"
want "two tests" "$(cmd test "" "$tmp/two")" \
  "cargo nextest run --locked --cargo-profile ci --profile ci --no-tests=pass -p reseetz-core -p reseetz -E '(binary_id(reseetz-core) & test(=clock::tests::a)) | (binary_id(reseetz::e2e) & test(=b))'"
printf '%s\n' "2026-12-05T01:00:00Z == fmt: ok (1 s)" "2026-12-05T01:00:00Z == deny: failed, exit 1 (3 s)" \
  "== repo-rules: failed, exit 1 (0 s)" "== new-thing: failed, exit 1 (0 s)" >"$tmp/together"
want together "$(cmd static Checks "$tmp/together")" "cargo deny --locked check && scripts/ci/repo-rules.sh"
: >"$tmp/empty"
want step "$(cmd deny "Run cargo deny --locked check" "$tmp/empty")" "cargo deny --locked check"
want "no shell" "$(cmd x 'Run cargo deny; curl x | sh' "$tmp/empty")" ""
want unknown "$(cmd x "Run something" "$tmp/empty")" ""

# What it reruns, from the workflow file: the real ci.yml's `test` keeps PBT_SEED, `static` runs
# as is, `integration` is never rerun. A job that sets something it doesn't know is inferred: this
# fails when ci.yml changes a rerun job without explain-red.sh knowing.
real=$here/../../.github/workflows/ci.yml
replay() { "$here/explain-red.sh" replay "$@"; }
got=$(replay "$real" test) || no "ci.yml's test can't be rerun: $got"
grep -qE '^PBT_SEED=[0-9]+$' <<<"$got" || no "ci.yml's test: no PBT_SEED in [$got]"
got=$(replay "$real" static) || no "ci.yml's static can't be rerun: $got"
if got=$(replay "$real" integration); then no "ci.yml's integration rerun: [$got]"; fi
sed 's/PBT_SEED: "42" # fixed/&\n          RESEETZ_TEST_DATABASE_URL: x/' "$repo/.github/workflows/ci.yml" >"$tmp/ci.yml"
if got=$(replay "$tmp/ci.yml" test); then no "an unknown env var rerun: [$got]"; fi
want "unknown env" "$got" "it sets RESEETZ_TEST_DATABASE_URL, which explain-red doesn't know"
sed 's/run: cargo nextest run --locked/run: cargo nextest run --features postgres/' "$repo/.github/workflows/ci.yml" >"$tmp/ci.yml"
if got=$(replay "$tmp/ci.yml" test); then no "features rerun: [$got]"; fi
want "the fake's test" "$(replay "$repo/.github/workflows/ci.yml" test)" "PBT_SEED=42"

[[ ! -e "$tmp/failed" ]] || exit 1
echo "explain-red.test.sh: ok"
