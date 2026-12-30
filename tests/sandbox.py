"""Decide whether this host can run TotemCLI's native isolated checks."""
import subprocess
import sys


def native_verifier():
    if sys.platform == "darwin":
        return True
    if sys.platform != "linux":
        return False
    # An installed bubblewrap still fails where the host forbids user namespaces.
    try:
        return subprocess.run(
            ["/usr/bin/bwrap", "--unshare-all", "--ro-bind", "/", "/", "/usr/bin/true"],
            capture_output=True, timeout=10,
        ).returncode == 0
    except (OSError, subprocess.SubprocessError):
        return False


NATIVE = native_verifier()
