#!/usr/bin/env bash
set -euo pipefail

lib="$LLVM_HOME/lib"
if [[ -d "$LLVM_HOME/lib64" ]]; then lib="$LLVM_HOME/lib64"; fi
case "$RUNNER_OS" in
  Linux) ext=so ;;
  macOS) ext=dylib ;;
  *) exit 2 ;;
esac
if [[ ! -e "$lib/libLLVM.$ext" ]]; then
  candidate=$(find -L "$lib" -maxdepth 1 -type f -name "libLLVM*.$ext*" -print -quit)
  ln -s "${candidate:?missing LLVM runtime}" "$lib/libLLVM.$ext"
fi
{
  echo "LLVM_SYS_${LLVM_SUFFIX}_PREFIX=$LLVM_HOME"
  echo "LLVM_HOME=$LLVM_HOME"
  echo "CC=$LLVM_HOME/bin/clang"
  echo "CXX=$LLVM_HOME/bin/clang++"
  if [[ "$RUNNER_OS" == Linux ]]; then
    echo "LD_LIBRARY_PATH=$lib"
    echo "CXXFLAGS=-stdlib=libc++ -I$LLVM_HOME/include/c++/v1"
    echo "LDFLAGS=-stdlib=libc++ -L$lib"
  else
    # Do not override the macOS system libc++ with DYLD_LIBRARY_PATH.
    sdk=$(xcrun --sdk macosx --show-sdk-path)
    echo "SDKROOT=$sdk"
    echo "CFLAGS=-isysroot $sdk"
    echo "CXXFLAGS=-isysroot $sdk -stdlib=libc++ -I$LLVM_HOME/include/c++/v1"
    echo "RUSTFLAGS=-C link-args=-Wl,-rpath,$lib"
    echo 'MACOSX_DEPLOYMENT_TARGET=11.0'
  fi
} >> "$GITHUB_ENV"
echo "$LLVM_HOME/bin" >> "$GITHUB_PATH"
