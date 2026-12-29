#!/bin/sh
# Builds the program that compares the linter with the official implementation (see src/reference_tests.rs).
#
#   git clone https://github.com/justinfrankel/jsfx ../jsfx-official
#   tools/reference/build.sh ../jsfx-official target/reference
#
# x86_64 Linux also needs nasm.
set -e
if [ $# -ne 2 ]; then
  echo "Usage: $0 <checkout of justinfrankel/jsfx> <output>" >&2
  exit 1
fi
here=$(cd "$(dirname "$0")" && pwd)
wdl="$1/WDL"
output="$2"
eel2="$wdl/eel2"
build=$(mktemp -d)
trap 'rm -rf "$build"' EXIT

# Without the optimizer, which removes some variables. It can only be disabled by comments in the code.
sed 's/ctx->optimizeDisableFlags=0;/ctx->optimizeDisableFlags=1;/' "$eel2/nseel-compiler.c" > "$build/nseel-compiler.c"

asm=""
flags=""
case "$(uname -s)-$(uname -m)" in
  Darwin-x86_64) asm="$eel2/asm-nseel-x64-macho.o" ;;
  Linux-x86_64)
    asm="$build/asm.o"
    nasm -D AMD64ABI -f elf64 "$eel2/asm-nseel-x64-sse.asm" -o "$asm"
    ;;
  *) flags="-fsigned-char" ;;
esac

# shellcheck disable=SC2086
cc -O1 -w $flags -DWDL_FFT_REALSIZE=8 -DNSEEL_LOOPFUNC_SUPPORT_MAXLEN=0 -I"$eel2" \
  "$here/reference.c" "$build/nseel-compiler.c" \
  "$eel2/nseel-caltab.c" "$eel2/nseel-cfunc.c" "$eel2/nseel-eval.c" "$eel2/nseel-lextab.c" "$eel2/nseel-ram.c" \
  "$eel2/nseel-yylex.c" "$wdl/fft.c" $asm -lm -o "$output"
