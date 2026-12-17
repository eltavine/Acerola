#!/usr/bin/env bash
set -euo pipefail

# Keep the compiler generating Rust fixture IR on the same LLVM generation
# as opt. Installing it must not change the workspace compiler.
case "$LLVM" in
  18) fixture=1.81.0 ;;
  19) fixture=1.86.0 ;;
  20) fixture=1.89.0 ;;
  21) fixture=1.94.0 ;;
  22) fixture=1.98.0 ;;
  23) fixture=$RUST_VERSION ;;
  *) exit 2 ;;
esac
rustup toolchain install "$fixture" --profile minimal --no-self-update
rustc +"$fixture" -vV | grep "^LLVM version: $LLVM\."
echo "AMICE_RUST_TOOLCHAIN=$fixture" >> "$GITHUB_ENV"

# Use Ubuntu's native LLVM 18 (including arm64); add only the requested
# signed apt.llvm.org suite for newer toolchains.
if (( LLVM > 18 )); then
  key="$RUNNER_TEMP/llvm.asc"
  curl --fail --location --retry 3 https://apt.llvm.org/llvm-snapshot.gpg.key -o "$key"
  fingerprint=$(gpg --show-keys --with-colons "$key" | awk -F: '$1 == "fpr" {print $10; exit}')
  [[ "$fingerprint" == 6084F3CF814B57C1CF12EFD515CF4D18AF4F7421 ]]
  sudo install -m 0644 "$key" /usr/share/keyrings/llvm.asc
  echo "deb [signed-by=/usr/share/keyrings/llvm.asc] https://apt.llvm.org/noble/ llvm-toolchain-noble-$LLVM main" \
    | sudo tee /etc/apt/sources.list.d/llvm.list
fi
sudo apt-get update
sudo apt-get install -y --no-install-recommends "llvm-$LLVM" "llvm-$LLVM-dev" \
  "clang-$LLVM" "lld-$LLVM" "libpolly-$LLVM-dev" "libclang-rt-$LLVM-dev" libtinfo6
prefix="/usr/lib/llvm-$LLVM"
[[ "$("$prefix/bin/llvm-config" --version)" == "$LLVM".* ]]
if [[ ! -e "$prefix/lib/libLLVM.so" ]]; then
  lib=$(find -L "$prefix/lib" -maxdepth 1 -name "libLLVM-$LLVM.so*" -print -quit)
  sudo ln -s "${lib:?missing LLVM shared library}" "$prefix/lib/libLLVM.so"
fi
echo "LLVM_SYS_${LLVM}1_PREFIX=$prefix" >> "$GITHUB_ENV"
echo "$prefix/bin" >> "$GITHUB_PATH"
