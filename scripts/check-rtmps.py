"""Disposable TLS front end for the native Sapflow check. Loopback only."""
import concurrent.futures
import os
from pathlib import Path
import runpy
import select
import secrets
import socket
import ssl
import subprocess
import sys
import tempfile
import time

stream = runpy.run_path(str(Path(__file__).with_name("check-stream.py")))
host = stream["host"]


def certificates(root, wrong_name):
    def openssl(*args):
        subprocess.run(["openssl", *args], check=True, cwd=root, stdout=subprocess.DEVNULL,
                       stderr=subprocess.PIPE, timeout=12)

    openssl("req", "-new", "-x509", "-nodes", "-newkey", "rsa:2048", "-days", "1",
            "-subj", "/CN=Studio test root", "-keyout", "ca.key", "-out", "ca.pem",
            "-addext", "basicConstraints=critical,CA:TRUE")
    openssl("req", "-new", "-nodes", "-newkey", "rsa:2048", "-subj", "/CN=Studio fixture",
            "-keyout", "server.key", "-out", "server.csr")
    name = "DNS:other.invalid" if wrong_name else "IP:"+host
    (root/"config").write_text("subjectAltName="+name+"\nbasicConstraints=CA:FALSE\nextendedKeyUsage=serverAuth\n")
    openssl("x509", "-req", "-days", "1", "-in", "server.csr", "-CA", "ca.pem",
            "-CAkey", "ca.key", "-CAcreateserial", "-out", "server.pem", "-extfile", "config")
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(root/"server.pem", root/"server.key")
    return context


def accept(sock, context):
    peer, _ = sock.accept()
    peer.settimeout(6)
    try:
        return context.wrap_socket(peer, server_side=True)
    except Exception:
        peer.close()
        raise


def proxy(listener, tls, port, mode):
    if mode in ("untrusted", "wrong-name"):
        try:
            with accept(listener, tls) as peer:
                assert not peer.recv(1), "Application bytes before TLS verification"
        except (ssl.SSLError, ConnectionError):
            return
        raise AssertionError("An invalid certificate was accepted")
    with accept(listener, tls) as probe:
        assert not probe.recv(1), "Server check sent application bytes"
    print("TLS check closed before RTMP, key or media", flush=True)
    with accept(listener, tls) as peer, socket.create_connection((host, port), timeout=5) as server:
        start = time.monotonic()
        stalled = False
        while time.monotonic()-start < 24:
            if mode == "pressure" and not stalled and time.monotonic()-start > 2:
                # Stop consuming uplink data while the picture is busy.
                time.sleep(1.25)
                stalled = True
            ready = [peer] if peer.pending() else select.select([peer,server],[],[],4)[0]
            assert ready, "TLS relay stalled"
            for source in ready:
                piece = source.recv(65536)
                if not piece:
                    if mode == "pressure":
                        assert stalled
                    return
                (server if source is peer else peer).sendall(piece)
        raise TimeoutError("TLS fixture timed out")


def run(exe, server, mode):
    with tempfile.TemporaryDirectory(prefix="studio-tls-") as tmp, socket.socket() as sock:
        root = Path(tmp)
        tls = certificates(root, mode == "wrong-name")
        sock.setsockopt(socket.SOL_SOCKET,socket.SO_RCVBUF,32768)
        sock.bind((host,0))
        sock.listen(2)
        sock.settimeout(9)
        options = dict(os.environ)
        options.pop("SSL_CERT_DIR",None)
        options.pop("SSL_CERT_FILE",None)
        if mode != "untrusted":
            options["SSL_CERT_FILE"] = str(root/"ca.pem")
        options["STUDIO_CHECK_PORT"] = str(sock.getsockname()[1])
        if mode == "pressure":
            options["STUDIO_STRESS_PATTERN"] = "1"
        with concurrent.futures.ThreadPoolExecutor(max_workers=1) as pool:
            rtmp = stream["port"]()
            future = pool.submit(proxy,sock,tls,rtmp,mode)
            if mode in ("wrong-name","untrusted"):
                options["STUDIO_CHECK_KEY"] = secrets.token_hex(16)
                output = subprocess.run([exe,tmp,"--secure","--expect-failure"],env=options,
                                        timeout=20, capture_output=True, text=True,check=True)
                assert "Could not verify" in output.stdout
                assert options["STUDIO_CHECK_KEY"] not in output.stdout + output.stderr
                stream["local_check"](root)
            else:
                stream["check_server"](exe,server,"deliver",secure=(rtmp,options,mode))
            future.result(timeout=6)
        print("RTMPS passed", mode, flush=True)


if __name__ == "__main__":
    exe, server = [str(Path(p).resolve()) for p in sys.argv[1:3]]
    for mode in sys.argv[3:] or ["pressure","untrusted","wrong-name"]:
        run(exe,server,mode)
