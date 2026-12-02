"""Round-trip Unix filenames through the sandboxed backup command."""
import os
import socket
import struct
import subprocess
import sys
import tempfile
from pathlib import Path
from zipfile import ZipFile


def backup(*args, **kwargs):
    return subprocess.run(["backup", *args], executable=sys.argv[1],
                          check=True, timeout=30, **kwargs)


# The helper mounts over /tmp before bind-mounting its inputs.
with tempfile.TemporaryDirectory(dir="/var/tmp") as temp:
    root = Path(temp)
    source = root / "grain"
    nested = Path("directory\nname") / "nested"
    data = source / "sandbox"
    (data / nested / "empty\ndir").mkdir(parents=True)
    name = nested / "file\nname;123"
    content = bytes(range(256))
    (data / name).write_bytes(content)
    (data / nested / "filename;123").write_bytes(b"distinct")
    (data / "link").symlink_to(name)
    (source / "log").write_bytes(b"grain log")
    os.mkfifo(data / "fifo")

    # An empty GrainInfo in a single Cap'n Proto segment.
    metadata = struct.pack("<IIQ", 0, 1, 0)
    archive = root / "backup.zip"
    with socket.socket(socket.AF_UNIX) as sock:
        sock.bind(str(data / "socket"))
        backup(archive, source, input=metadata)
    with ZipFile(archive) as z:
        assert z.read(f"data/{name}") == content
        assert z.read("log") == b"grain log"

    dest = root / "restore"
    dest.mkdir()
    assert backup("-r", archive, dest, capture_output=True).stdout == metadata
    data = dest / "sandbox"
    assert (data / name).read_bytes() == content
    assert (data / nested / "filename;123").read_bytes() == b"distinct"
    assert (data / nested / "empty\ndir").is_dir()
    assert (data / "link").readlink() == name
    assert not (data / "fifo").exists()
    assert not (data / "socket").exists()

    # Restored grains can be backed up again before opening creates a new log.
    second = root / "second.zip"
    backup(second, dest, input=metadata)
    with ZipFile(second) as z:
        assert z.read(f"data/{name}") == content
        assert "log" not in z.namelist()
