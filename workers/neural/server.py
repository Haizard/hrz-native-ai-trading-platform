"""Authenticated internal neural research worker. Run behind a private network."""
import hashlib
import hmac
import importlib.util
import json
import math
import os
from pathlib import Path
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import tempfile
import threading
import time
import torch
from models import ARCHITECTURES, ResearchModel, backtest, fit, predict
from replay import run_replay

TOKEN = os.environ.get("NEURAL_WORKER_TOKEN", "")
if not TOKEN:
    raise SystemExit("NEURAL_WORKER_TOKEN is required")
torch.set_num_threads(max(1, min(4, int(os.environ.get("NEURAL_THREADS", "2")))))
DEVICE = os.environ.get("NEURAL_DEVICE", "cpu")
if DEVICE not in ("cpu", "cuda") or (DEVICE == "cuda" and not torch.cuda.is_available()):
    raise SystemExit("requested device is unavailable")
ROOT = Path(os.environ.get("NEURAL_MODEL_DIR", "/models"))
ROOT.mkdir(parents=True, exist_ok=True)
TRAIN = threading.Lock()
INFER = threading.Lock()
CACHE = {}
CACHE_LOCK = threading.Lock()
MAX_BODY = 24 * 1024 * 1024

def location(source, symbol, timeframe, architecture):
    if not isinstance(source, str) or not 0 < len(source) <= 96 or not isinstance(symbol, str) or not isinstance(timeframe, str) or not 0 < len(symbol) <= 40 or not 0 < len(timeframe) <= 12 or architecture not in ARCHITECTURES:
        raise ValueError("invalid model key")
    key = json.dumps([source, symbol.upper(), timeframe, architecture], separators=(",", ":"))
    return ROOT / (hashlib.sha256(key.encode()).hexdigest() + ".pt")

def version_path(base, timestamp):
    return base.with_name(base.stem + "." + str(timestamp) + ".pt")

def point_in_time_path(base, as_of):
    candidates = []
    for path in ROOT.glob(base.stem + ".*.pt"):
        try:
            timestamp = int(path.name.split(".")[-2])
            if timestamp <= as_of:
                candidates.append((timestamp, path))
        except ValueError:
            continue
    return max(candidates, default=(0, None), key=lambda pair: pair[0])[1]

def save(path, artifact):
    with tempfile.NamedTemporaryFile(dir=ROOT, suffix=".tmp", delete=False) as f:
        temporary = f.name
    try:
        torch.save(artifact, temporary)
        os.replace(temporary, path)
    finally:
        if os.path.exists(temporary):
            os.unlink(temporary)
    with CACHE_LOCK:
        CACHE.pop(str(path), None)

def read(path):
    stamp = path.stat().st_mtime_ns
    with CACHE_LOCK:
        cached = CACHE.get(str(path))
        if cached and cached[0] == stamp:
            return cached[1]
    artifact = torch.load(path, map_location="cpu", weights_only=True)
    model = ResearchModel(artifact["architecture"]).to(DEVICE)
    model.load_state_dict(artifact["state"])
    model.eval()
    artifact["_model"] = model
    with CACHE_LOCK:
        if len(CACHE) >= 32:
            CACHE.clear()
        CACHE[str(path)] = (stamp, artifact)
    return artifact

def ordered(rows, key, as_of):
    if not isinstance(rows, list) or len(rows) > 5000:
        raise ValueError("invalid history size")
    stamps = [int(r[key]) for r in rows]
    if any(a >= b for a, b in zip(stamps, stamps[1:])) or any(t > as_of for t in stamps):
        raise ValueError("history must be strictly ordered and point-in-time")
    return rows

def training_inputs(req):
    symbol, timeframe = req["symbol"], req["timeframe"]
    source = req["source"]
    archs = req["architectures"]
    if not isinstance(archs, list) or not archs or len(archs) > len(ARCHITECTURES) or len(set(archs)) != len(archs) or any(a not in ARCHITECTURES for a in archs):
        raise ValueError("invalid architectures")
    epochs, horizon = int(req.get("epochs", 5)), int(req.get("horizon", 1))
    if not 1 <= epochs <= 30 or not 1 <= horizon <= 50:
        raise ValueError("invalid training parameters")
    as_of = int(req["as_of_ns"])
    candles = ordered(req.get("candles", []), "open_time", as_of)
    books = ordered(req.get("books", []), "timestamp", as_of)
    if any(str(r.get("symbol", "")).upper() != symbol.upper() for r in candles + books):
        raise ValueError("symbol mismatch")
    location(source, symbol, timeframe, archs[0])
    return source, symbol, timeframe, archs, epochs, horizon, as_of, candles, books

def train(req):
    source, symbol, timeframe, archs, epochs, horizon, as_of, candles, books = training_inputs(req)
    results = []
    if not TRAIN.acquire(blocking=False):
        raise ValueError("training worker busy")
    try:
        for architecture in archs:
            path = location(source, symbol, timeframe, architecture)
            try:
                rows = books if architecture == "deeplob" else candles
                artifact = fit(architecture, rows, horizon, epochs, DEVICE)
                artifact.update(source=source, symbol=symbol.upper(), timeframe=timeframe,
                                trained_at_ns=time.time_ns(), data_as_of_ns=as_of)
                save(version_path(path, artifact["trained_at_ns"]), artifact)
                results.append({k: artifact[k] for k in ("architecture", "train_windows", "holdout_windows", "holdout_accuracy", "trained_at_ns")})
            except (ValueError, RuntimeError, KeyError) as exc:
                results.append({"architecture": architecture, "error": str(exc)})
    finally:
        TRAIN.release()
    return {"models": results}

def evaluate(req):
    _, _, _, archs, epochs, horizon, _, candles, books = training_inputs(req)
    cost = float(req.get("cost_bps", 10))
    if not math.isfinite(cost) or not 0 <= cost <= 1000:
        raise ValueError("invalid round-trip cost")
    if not TRAIN.acquire(blocking=False):
        raise ValueError("training worker busy")
    results = []
    try:
        for architecture in archs:
            try:
                rows = books if architecture == "deeplob" else candles
                results.append(backtest(architecture, rows, horizon, epochs, cost, DEVICE))
            except (ValueError, RuntimeError, KeyError) as exc:
                results.append({"architecture": architecture, "error": str(exc)})
    finally:
        TRAIN.release()
    return {"models": results}

def replay(req):
    if not TRAIN.acquire(blocking=False):
        raise ValueError("training worker busy")
    try:
        return run_replay(req, DEVICE, location, read)
    finally:
        TRAIN.release()

def inference(req):
    symbol, as_of = req["symbol"], int(req["as_of_ns"])
    source = req["source"]
    frames = req["frames"]
    if not isinstance(frames, list) or len(frames) > 8:
        raise ValueError("invalid frames")
    books = ordered(req.get("books", []), "timestamp", as_of)
    if any(str(r.get("symbol", "")).upper() != symbol.upper() for r in books):
        raise ValueError("symbol mismatch")
    results = []
    with INFER:
        for frame in frames:
            timeframe = frame["timeframe"]
            candles = ordered(frame["candles"], "open_time", as_of)
            if any(str(r.get("symbol", "")).upper() != symbol.upper() for r in candles):
                raise ValueError("symbol mismatch")
            for architecture in ARCHITECTURES:
                path = point_in_time_path(location(source, symbol, timeframe, architecture), as_of)
                if path is None:
                    continue
                try:
                    artifact = read(path)
                    if artifact["trained_at_ns"] > as_of or artifact["data_as_of_ns"] > as_of:
                        continue
                    rows = books if architecture == "deeplob" else candles
                    output = predict(artifact, rows, DEVICE)
                    results.append({"timeframe": timeframe, "architecture": architecture,
                                    "trained_at_ns": artifact["trained_at_ns"],
                                    "holdout_accuracy": artifact["holdout_accuracy"],
                                    "holdout_windows": artifact["holdout_windows"], **output})
                except (ValueError, RuntimeError, KeyError) as exc:
                    results.append({"timeframe": timeframe, "architecture": architecture, "error": str(exc)})
    return {"models": results}

class Handler(BaseHTTPRequestHandler):
    def reply(self, code, value):
        data = json.dumps(value, allow_nan=False).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_POST(self):
        supplied = self.headers.get("Authorization", "")
        if not hmac.compare_digest(supplied, "Bearer " + TOKEN):
            self.reply(401, {"error": "unauthorized"})
            return
        if self.path not in ("/train", "/backtest", "/predict", "/replay"):
            self.reply(404, {"error": "not found"})
            return
        try:
            length = int(self.headers.get("Content-Length", "0"))
            if not 0 < length <= MAX_BODY:
                self.reply(413, {"error": "invalid request size"})
                return
            self.connection.settimeout(30)
            req = json.loads(self.rfile.read(length))
            result = (train(req) if self.path == "/train" else evaluate(req) if self.path == "/backtest"
                      else replay(req) if self.path == "/replay" else inference(req))
            self.reply(200, result)
        except (ValueError, KeyError, TypeError, OSError) as exc:
            self.reply(400, {"error": str(exc)})

    def do_GET(self):
        supplied = self.headers.get("Authorization", "")
        if not hmac.compare_digest(supplied, "Bearer " + TOKEN):
            self.reply(401, {"error": "unauthorized"})
            return
        if self.path != "/health":
            self.reply(404, {"error": "not found"})
            return
        mamba = DEVICE == "cuda" and importlib.util.find_spec("mamba_ssm") is not None
        self.reply(200, {"device": DEVICE, "training_busy": TRAIN.locked(),
                         "architectures": [a for a in ARCHITECTURES if a != "mamba" or mamba]})

    def log_message(self, format, *args):
        pass

if __name__ == "__main__":
    ThreadingHTTPServer(("0.0.0.0", int(os.environ.get("NEURAL_PORT", "8091"))), Handler).serve_forever()
