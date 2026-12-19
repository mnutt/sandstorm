"""Parse the file delivered by the bridge's maildir writer."""
import resource
import signal
import subprocess
import sys
import tempfile
from email import policy
from email.parser import BytesParser
from pathlib import Path


def deliver(directory, kind, **kwargs):
    return subprocess.run([sys.argv[1], directory, kind], **kwargs)


def limit_file_size():
    signal.signal(signal.SIGXFSZ, signal.SIG_IGN)
    resource.setrlimit(resource.RLIMIT_FSIZE, (32, 32))


with tempfile.TemporaryDirectory() as name:
    directory = Path(name)
    tmp = directory / 'tmp'
    new = directory / 'new'
    tmp.mkdir()
    new.mkdir()

    for kind in ['plain', 'empty', 'multipart']:
        deliver(directory, kind, check=True)
        path, = new.iterdir()
        msg = BytesParser(policy=policy.default).parsebytes(path.read_bytes())
        assert all(not part.defects for part in msg.walk())
        assert not list(tmp.iterdir())
        path.unlink()
        if kind == 'plain':
            assert msg.get_content_type() == 'text/plain'
            assert msg.get_content() == 'Plain text\nsecond line'
            continue

        if kind == 'empty':
            assert msg['Message-ID'] == '<empty@example.test>'
            assert msg.get_content_type() == 'multipart/related'
            body, file = msg.iter_parts()
            assert msg.get_param('type') == body.get_content_type() == 'text/plain'
            assert body.get_content() == ''
            assert file.get_content_type() == 'application/octet-stream'
            assert file.get_content_disposition() == 'inline'
            assert file['Content-ID'] == '<empty-file@example.test>'
            assert file.get_payload(decode=True) == b''
            continue

        assert msg['From'].addresses[0].display_name == 'River, "Jay" \\ West'
        assert msg['From'].addresses[0].addr_spec == 'jay@example.test'
        assert [a.addr_spec for a in msg['To'].addresses] == ['alex@example.test', 'rory@example.test']
        assert msg['Reply-To'].addresses[0].addr_spec == 'reply@example.test'
        assert msg['Date'].datetime.isoformat() == '2024-01-01T00:00:00+00:00'
        assert msg['Subject'] == 'Collection update'
        assert msg['Message-ID'] == '<current@example.test>'
        assert msg['References'] == '<first@example.test> <second@example.test>'
        assert msg['In-Reply-To'] == '<second@example.test>'
        assert msg.get_content_type() == 'multipart/mixed'
        alternative, attachment = msg.iter_parts()
        assert alternative.get_content_type() == 'multipart/alternative'
        plain, related = alternative.iter_parts()
        assert plain.get_content() == 'Plain text\nsecond line'
        assert related.get_content_type() == 'multipart/related'
        assert related.get_param('type') == 'text/html'
        html, image = related.iter_parts()
        assert html.get_content() == '<img src="cid:logo@example.test">'
        assert image['Content-ID'] == '<logo@example.test>'
        assert image.get_content_disposition() == 'inline'
        assert image.get_payload(decode=True) == b'image bytes'
        assert attachment.get_filename() == 'annual, report.bin'
        assert attachment.get_content_disposition() == 'attachment'
        assert attachment.get_payload(decode=True) == bytes(i % 256 for i in range(8000))

    assert deliver(directory, 'plain', preexec_fn=limit_file_size).returncode == 1
    assert not list(tmp.iterdir()) and not list(new.iterdir())
    new.rmdir()  # Fail publication after a successful write.
    assert deliver(directory, 'plain').returncode == 1
    assert not list(tmp.iterdir())
