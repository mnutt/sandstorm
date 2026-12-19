#!/bin/bash
# Ekam treats paths under deps/ as real files, so Bash can open this wrapper.
set -euo pipefail

compiler=$1
shift

# The pinned compile.ekam-rule passes flags followed by -c INPUT -o OUTPUT.
# Let the compiler handle other invocation forms unchanged.
if (( $# < 4 )) || [[ ${@: -4:1} != -c || ${@: -2:1} != -o ]]; then
  exec "$compiler" "$@"
fi
input=${@: -3:1}
output=${@: -1}
flags=("${@:1:$#-4}")
case "$input" in
  *.c) extension=i ;;
  *)   extension=ii ;;
esac

# Only the preprocessor needs Ekam's virtual paths. Run it even on cache hits
# so Ekam sees every header read and can track changing dependencies.
work=$(mktemp -d /tmp/sandstorm-ccache.XXXXXXXX)
trap 'rm -rf "$work"' EXIT
"$compiler" "${flags[@]}" -E "$input" > "$work/source.$extension"

# ccache needs real filesystem paths. Clang ignores preprocessing flags on
# .i/.ii inputs. Copy the result back under Ekam's interceptor on success.
env -u LD_PRELOAD -u DYLD_INSERT_LIBRARIES CCACHE_NODIRECT=1 \
  ccache "$compiler" "${flags[@]}" -Wno-unused-command-line-argument \
  -c "$work/source.$extension" -o "$work/result.o"
cat "$work/result.o" > "$output"
