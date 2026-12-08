#!/usr/bin/env python3
"""Count participants on the local Cubie SFU without exposing room data."""
import base64
import hashlib
import hmac
import json
import shlex
import time
import urllib.request
from pathlib import Path


def encoded(value):
    return base64.urlsafe_b64encode(value).rstrip(b"=")


keys = next(line for line in Path("/opt/cubie/secrets.env").read_text().splitlines() if line.startswith("LIVEKIT_KEYS="))
value = " ".join(shlex.split(keys.split("=", 1)[1], comments=False))
key, secret = (part.strip() for part in value.split(":", 1))
header = {"alg": "HS256", "typ": "JWT"}
claims = {"iss": key, "exp": int(time.time()) + 30, "video": {"roomList": True}}
signed = b".".join(encoded(json.dumps(value).encode()) for value in (header, claims))
signature = encoded(hmac.new(secret.encode(), signed, hashlib.sha256).digest())
request = urllib.request.Request(
    "http://127.0.0.1:7880/twirp/livekit.RoomService/ListRooms", data=b"{}",
    headers={"Content-Type": "application/json", "Authorization": "Bearer " + (signed + b"." + signature).decode()},
)
with urllib.request.urlopen(request, timeout=5) as response:
    print(sum(room.get("num_participants", 0) for room in json.load(response).get("rooms", [])))
