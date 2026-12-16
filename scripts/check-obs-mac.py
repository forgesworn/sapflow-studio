"""Run only the installed OBS binary, with temporary HOME and generated colour sources."""
import hashlib
import json
import os
from pathlib import Path
import runpy
import secrets
import socket
import subprocess
import sys
import tempfile
import time
import uuid

OBS = "/Applications/OBS.app/Contents/MacOS/OBS"
TITLE = "Studio disposable test"


def config_hash():
    root = Path.home() / "Library/Application Support/obs-studio"
    return {str(f.relative_to(root)): hashlib.sha256(f.read_bytes()).hexdigest()
            for folder in [root / "basic/profiles", root / "basic/scenes"]
            for f in folder.rglob("*") if f.is_file() and not f.is_symlink()}


def fixture(home, port, password):
    root = home / "Library/Application Support/obs-studio"
    profile = root / "basic/profiles/Studio"
    scenes = root / "basic/scenes"
    profile.mkdir(parents=True)
    scenes.mkdir()
    ws = root / "plugin_config/obs-websocket"
    ws.mkdir(parents=True)
    (ws / "config.json").write_text(json.dumps({
        "server_enabled": bool(port), "server_port": port, "auth_required": True,
        "server_password": password, "first_load": False, "alerts_enabled": False
    }))
    settings = f"""[General]
FirstRun=true
LastVersion=536870916
MacOSPermissionsDialogLastShown=1
EnableAutoUpdates=false
ConfirmOnExit=false
[Basic]
Profile=Studio
ProfileDir=Studio
SceneCollection={TITLE}
SceneCollectionFile=Studio
[BasicWindow]
PreviewEnabled=true
[OBSWebSocket]
ServerEnabled={str(bool(port)).lower()}
ServerPort={port}
AuthRequired=true
ServerPassword={password}
AlertsEnabled=false
FirstLoad=false
"""
    for file in ["global.ini", "user.ini"]:
        (root / file).write_text(settings)
    (home / "recording").mkdir()
    (profile / "basic.ini").write_text(f"""[General]
Name=Studio
[Video]
BaseCX=640
BaseCY=360
OutputCX=640
OutputCY=360
FPSCommon=30
[Output]
Mode=Simple
[SimpleOutput]
FilePath={home}/recording
RecFormat2=mkv
RecQuality=Small
RecEncoder=x264
""")
    data = dict(name=TITLE, current_scene="Blue", current_program_scene="Blue",
                sources=[], scene_order=[], current_transition="Cut")
    for name, colour in [("Blue", 0xffe65726), ("Amber", 0xff2787ea)]:
        bg = name + " fill"
        uid = str(uuid.uuid4())
        data["sources"].extend([
            dict(name=bg, id="color_source", versioned_id="color_source_v3", uuid=uid,
                 settings=dict(color=colour, width=640, height=360)),
            dict(name=name, id="scene", versioned_id="scene", uuid=str(uuid.uuid4()),
                 settings=dict(items=[dict(name=bg, id=1, source_uuid=uid, visible=True,
                                         scale=dict(x=1,y=1),align=5)]))])
        data["scene_order"].append(dict(name=name))
    (scenes / "Studio.json").write_text(json.dumps(data))
    data["current_scene"] = "Amber"
    path = home / "collection.json"
    path.write_text(json.dumps(data))
    return path


def isolated_environment(home):
    env = dict(os.environ, HOME=str(home), CFFIXED_USER_HOME=str(home))
    path = subprocess.check_output(["/usr/bin/swift","-e",
        "import Foundation; print(NSSearchPathForDirectoriesInDomains(.applicationSupportDirectory,.userDomainMask,true)[0])"],
        env=env, text=True).strip()
    if Path(path).resolve() != home / "Library/Application Support":
        raise RuntimeError("Could not isolate OBS configuration")
    return env


def run(check):
    if sys.platform != "darwin" or subprocess.run(["pgrep","-x","OBS"], capture_output=True).returncode == 0:
        raise SystemExit("Requires a Mac without a running OBS session.")
    original = config_hash()
    with tempfile.TemporaryDirectory(prefix="studio-obs-") as tmp:
        home = Path(tmp).resolve()
        env = isolated_environment(home)
        with socket.socket() as sock:
            sock.bind(("127.0.0.1",0))
            port = sock.getsockname()[1]
        password = secrets.token_urlsafe(32)
        file = fixture(home, port, password)
        with (home / "obs.log").open("w") as log:
            p = subprocess.Popen([OBS, "--disable-updater", "--disable-shutdown-check", "--disable-missing-files-check",
                                  "--profile", "Studio", "--collection", TITLE, "--startrecording"],
                                 env=env, cwd=home, stdout=log, stderr=log)
            try:
                deadline = time.monotonic()+17
                while p.poll() is None and time.monotonic() < deadline:
                    try:
                        with socket.create_connection(("127.0.0.1",port), timeout=.25):
                            break
                    except OSError:
                        time.sleep(.25)
                else:
                    raise RuntimeError("Disposable OBS did not start its WebSocket")
                time.sleep(2)
                subprocess.run([check, str(file)], timeout=25, check=True,
                               env=dict(os.environ, STUDIO_CHECK_PORT=str(port), STUDIO_CHECK_PASSWORD=password))
            except Exception:
                for line in (home / "obs.log").read_text(errors="replace").splitlines()[-45:]:
                    if "scene" in line.lower() and "password" not in line.lower():
                        print(line.replace(password,"[redacted]")[:200])
                raise
            finally:
                if p.poll() is None:
                    p.terminate()
                    try:
                        p.wait(timeout=6)
                    except subprocess.TimeoutExpired:
                        p.kill()
                        p.wait()
                if original != config_hash():
                    raise RuntimeError("OBS settings changed during the test")
                print("Original scene and profile contents unchanged. Fixture stopped.")
        [wav] = home.glob("Test tone */Audio-001.wav")
        verify = runpy.run_path(str(Path(__file__).with_name("check-audio.py")))["verify"]
        frames = verify(wav)
        entries = [json.loads(line) for line in (wav.parent/"Cues.jsonl").read_text().splitlines()]
        assert [e["event"] for e in entries] == ["start","cue","cue","cue","stop"]
        assert entries[1]["obs_ms"] < entries[2]["obs_ms"] and entries[3]["obs_ms"] is None
        assert entries[1]["frame"] < entries[2]["frame"] < entries[3]["frame"] <= frames == entries[4]["frame"]
        assert entries[3]["audio_ms"] - entries[2]["audio_ms"] >= 900
        print("Three audio cues including one after OBS disconnect, final frame count matches.")
        [recording] = (home / "recording").glob("*.mkv")
        # Downsample one RGB pixel per video frame to verify the two test colours.
        frames = subprocess.check_output(["ffmpeg","-v","error","-i",str(recording),
            "-vf","scale=1:1","-pix_fmt","rgb24","-f","rawvideo","-"],timeout=15)
        blue = sum(b > r+80 for r,b in zip(frames[0::3],frames[2::3]))
        amber = sum(r > b+80 for r,b in zip(frames[0::3],frames[2::3]))
        if min(blue,amber) < 5:
            raise RuntimeError(f"Recording lacks both scenes ({blue}, {amber})")
        print(f"Decoded {blue} blue and {amber} amber frames from the temporary OBS recording.")


if __name__ == "__main__":
    run(str(Path(sys.argv[1]).resolve()))
