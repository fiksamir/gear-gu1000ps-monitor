"""Sends the built firmware to the board over Wi-Fi: ota.py firmware.bin host.

The PC connects to the board and not the other way round, so the Windows
firewall needs no exception.
"""
import hashlib
import re
import sys
import time
from pathlib import Path

import requests
from requests.auth import HTTPDigestAuth

image = Path(sys.argv[1]).read_bytes()
board = "http://" + sys.argv[2]
secrets = (Path(__file__).parent / "include" / "secrets.h").read_text(encoding="utf-8")
found = re.search(r'OTA_PASSWORD\[\]\s*=\s*"([^"]+)"', secrets)
if not found:
    sys.exit("OTA_PASSWORD is not set in include/secrets.h")

http = requests.Session()
http.auth = HTTPDigestAuth("gear", found.group(1))
# Logs in first, so that the image is sent only once.
login = http.get(board + "/update", timeout=15)
if login.status_code != 200:
    sys.exit(f"The board refused: {login.status_code}")
before = http.get(board + "/debug", timeout=15).json()["image"]

print(f"Sending {len(image)} bytes to {board}")
sent = http.post(
    board + "/update",
    params={"md5": hashlib.md5(image).hexdigest()},
    files={"firmware": image},
    timeout=(15, 180),
)
if sent.status_code != 200:
    sys.exit(f"The update failed: {sent.status_code} {sent.text}")

print("Restarting", end="", flush=True)
for _ in range(20):
    time.sleep(2)
    print(".", end="", flush=True)
    try:
        now = requests.get(board + "/debug", timeout=5).json()
    except (requests.RequestException, ValueError):
        continue
    if now["image"] != before:
        print(f"\nRunning the build of {now['built']} from {now['image']}")
        sys.exit()
    if now["uptime_s"] < 60:
        sys.exit("\nThe board went back to the previous firmware")
sys.exit("\nThe board has not come back")
