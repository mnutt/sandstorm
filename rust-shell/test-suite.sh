#!/usr/bin/env bash
# Keep the full output in testlog.txt, even when Actions folds the details.
set -eu
name=$1
shift
heading= pass= fail= reset=
if [[ -z ${NO_COLOR:-} && ${FORCE_COLOR:-} != 0 && ( -t 1 || -n ${FORCE_COLOR:-} ) ]]; then
  heading=$'\e[1;36m'
  pass=$'\e[1;32m'
  fail=$'\e[1;31m'
  reset=$'\e[0m'
fi
rerun=
if [[ $name == Recovery ]]; then
  name="Recovery · ${RUST_RECOVERY_CASE:-default}"
  rerun="make -C rust-shell test-recovery${RUST_RECOVERY_CASE:+ RUST_RECOVERY_CASE=$RUST_RECOVERY_CASE}"
fi

if [[ ${GITHUB_ACTIONS:-} == true ]]; then
  echo "::group::$name"
else
  printf '\n%s== %s ==%s\n' "$heading" "$name" "$reset"
fi

SECONDS=0
rc=0
"$@" || rc=$?
elapsed=$SECONDS
result=Passed
color=$pass
if ((rc)); then result=Failed; color=$fail; fi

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
  # Actions renders errors in red. Keep escape codes out of the annotation.
  if ((rc)); then color='::error::'; reset=; fi
fi
printf '%s%s%s  %s (%ds)\n' "$color" "$result" "$reset" "$name" "$elapsed"
if ((rc)) && [[ -n $rerun ]]; then
  echo "Rerun with $rerun"
fi
exit "$rc"
