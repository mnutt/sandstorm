"""Stream a long build command directly and report elapsed time during quiet phases."""

import subprocess
import sys
import time


def main(label, command):
    start = time.monotonic()
    with subprocess.Popen(command) as process:
        try:
            while True:
                try:
                    status = process.wait(timeout=30)
                    return status if status >= 0 else 128 - status
                except subprocess.TimeoutExpired:
                    elapsed = int(time.monotonic() - start)
                    print(f"{label} still running ({elapsed // 60}m {elapsed % 60:02}s)", flush=True)
        except KeyboardInterrupt:
            process.terminate()
            raise


if __name__ == "__main__":
    sys.exit(main(sys.argv[1], sys.argv[2:]))
