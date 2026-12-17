"""Reject unloadable or inactive plugin builds before staging release artifacts."""
import os
from pathlib import Path
import subprocess
import sys


def main(plugin):
    ir = b"""define i32 @choose(i32 %x) {
  switch i32 %x, label %other [i32 7, label %special]
other: ret i32 %x
special: ret i32 42
}
"""
    env = dict(os.environ, AMICE_PASS_ORDER="LowerSwitch", AMICE_LOWER_SWITCH="true",
               AMICE_LOWER_SWITCH_WITH_DUMMY_CODE="false", AMICE_VALIDATION_POLICY="error")
    result = subprocess.run(["opt", f"--load-pass-plugin={plugin.resolve()}", "-passes=default<O0>",
                             "-verify-each", "-S", "-o", "-"], input=ir, stdout=subprocess.PIPE,
                            env=env, check=True, timeout=90)
    if b"switch i32" in result.stdout or b"@choose(" not in result.stdout or b"ret i32 42" not in result.stdout:
        raise RuntimeError(f"{plugin} did not lower the switch")


if __name__ == "__main__":
    main(Path(sys.argv[1]))
