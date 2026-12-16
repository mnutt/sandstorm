#!/usr/bin/env bash
# Keep the full output in testlog.txt, even when Actions folds the details.
set -eu
name=$1
shift
rerun=
if [[ $name == Recovery ]]; then
  name="Recovery · ${RUST_RECOVERY_CASE:-default}"
  rerun="make -C rust-shell test-recovery${RUST_RECOVERY_CASE:+ RUST_RECOVERY_CASE=$RUST_RECOVERY_CASE}"
fi

if [[ ${GITHUB_ACTIONS:-} == true ]]; then
  echo "::group::$name"
else
  printf '\n== %s ==\n' "$name"
fi

SECONDS=0
rc=0
"$@" || rc=$?
elapsed=$SECONDS
result=Passed
if ((rc)); then result=Failed; fi

if [[ ${GITHUB_ACTIONS:-} == true ]]; then
  echo '::endgroup::'
  if [[ -n ${GITHUB_STEP_SUMMARY:-} ]]; then
    if [[ ! -s $GITHUB_STEP_SUMMARY ]]; then
      printf '### Rust shell tests\n\n| Suite | Result | Time |\n| --- | --- | ---: |\n' >> "$GITHUB_STEP_SUMMARY"
    fi
    printf '| %s | %s | %ds |\n' "$name" "$result" "$elapsed" >> "$GITHUB_STEP_SUMMARY"
    if ((rc)) && [[ -n $rerun ]]; then
      printf '\nRerun locally with `%s`\n' "$rerun" >> "$GITHUB_STEP_SUMMARY"
    fi
  fi
  if ((rc)); then printf '::error::'; fi
fi
printf '%s  %s (%ds)\n' "$result" "$name" "$elapsed"
if ((rc)) && [[ -n $rerun ]]; then
  echo "Rerun with $rerun"
fi
exit "$rc"
