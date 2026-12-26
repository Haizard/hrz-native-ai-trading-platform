"""Point-in-time portfolio replay for trained checkpoints or walk-forward models."""
from bisect import bisect_left, bisect_right
from pathlib import Path
from models import (ARCHITECTURES, LENGTH, book_features, candle_features, fit,
                    predict_windows)

def run_replay(req, device, locate, read):
    source, symbol = req["source"], req["symbol"]
    points = req["decision_times"]
    frames = req["frames"]
    archs = req["architectures"]
    mode = req.get("mode", "walk_forward")
    epochs, horizon = int(req.get("epochs", 5)), int(req.get("horizon", 4))
    every = int(req.get("retrain_every", 1000))
    minimum = int(req.get("min_history", 1200))
    if (mode not in ("walk_forward", "checkpoints") or not isinstance(points, list)
        or len(points) > 5000 or any(not isinstance(t, int) for t in points)
        or any(a >= b for a, b in zip(points, points[1:]))
        or not isinstance(frames, list) or not 1 <= len(frames) <= 8
        or not isinstance(archs, list) or not archs or len(set(archs)) != len(archs)
        or any(a not in ARCHITECTURES for a in archs) or not 1 <= epochs <= 30
        or not 1 <= horizon <= 50 or not 100 <= every <= 5000
        or not 200 <= minimum <= 5000):
        raise ValueError("invalid replay parameters")
    if mode == "walk_forward" and len(points) > every * 8 + minimum:
        raise ValueError("replay exceeds eight retraining folds")
    as_of = int(req["as_of_ns"])
    if points and points[-1] > as_of:
        raise ValueError("future decision time")
    books = req.get("books", [])
    if not isinstance(books, list) or len(books) > 5000:
        raise ValueError("invalid book history")
    book_times = [int(b["timestamp"]) for b in books]
    if any(a >= b for a, b in zip(book_times, book_times[1:])) or any(t > as_of for t in book_times):
        raise ValueError("invalid book timestamps")
    if any(b.get("symbol", "").upper() != symbol.upper() for b in books):
        raise ValueError("book symbol mismatch")
    outputs = {t: [] for t in points}
    warnings = []
    for frame in frames:
        tf = frame["timeframe"]
        duration = int(frame["duration_ns"])
        candles = frame["candles"]
        if duration <= 0 or not isinstance(candles, list) or len(candles) > 5000:
            raise ValueError("invalid frame")
        times = [int(c["open_time"]) + duration for c in candles]
        if (any(a >= b for a, b in zip(times, times[1:])) or any(t > as_of for t in times)
            or any(c.get("symbol", "").upper() != symbol.upper() for c in candles)):
            raise ValueError("invalid candle history")
        for arch in archs:
            rows, row_times = (books, book_times) if arch == "deeplob" else (candles, times)
            try:
                features, _ = book_features(rows) if arch == "deeplob" else candle_features(rows)
                ends = [bisect_right(row_times, t) for t in points]
                groups = []
                if mode == "checkpoints":
                    base = locate(source, symbol, tf, arch)
                    versions = []
                    for path in base.parent.glob(base.stem + ".*.pt"):
                        try:
                            versions.append((int(path.name.split(".")[-2]), path))
                        except ValueError:
                            continue
                    versions.sort()
                    stamps = [v[0] for v in versions]
                    by_path = {}
                    for i, t in enumerate(points):
                        v = bisect_right(stamps, t) - 1
                        if ends[i] >= LENGTH and v >= 0:
                            by_path.setdefault(versions[v][1], []).append(i)
                    for path, indices in by_path.items():
                        artifact = read(path)
                        indices = [i for i in indices if artifact["trained_at_ns"] <= points[i]
                                   and artifact["data_as_of_ns"] <= points[i]]
                        if indices:
                            groups.append((artifact, indices, artifact["trained_at_ns"]))
                else:
                    first = next((i for i, t in enumerate(points)
                                  if bisect_left(row_times, t) >= minimum), None)
                    if first is None:
                        warnings.append(f"{tf}/{arch}: insufficient warmup")
                        continue
                    if (len(points) - first + every - 1) // every > 8:
                        raise ValueError("replay exceeds eight retraining folds")
                    for start in range(first, len(points), every):
                        cutoff = points[start]
                        prefix = bisect_left(row_times, cutoff)
                        artifact = fit(arch, rows[:prefix], horizon, epochs, device)
                        groups.append((artifact, list(range(start, min(start + every, len(points)))), cutoff - 1))
                for artifact, indices, trained in groups:
                    indices = [i for i in indices if ends[i] >= LENGTH]
                    probs = predict_windows(artifact, features, [ends[i] for i in indices], device)
                    for i, p in zip(indices, probs):
                        outputs[points[i]].append({"timeframe": tf, "architecture": arch,
                            "trained_at_ns": trained, "holdout_accuracy": artifact["holdout_accuracy"],
                            "holdout_windows": artifact["holdout_windows"], "probability_up": p})
            except (ValueError, RuntimeError, KeyError) as exc:
                warnings.append(f"{tf}/{arch}: {exc}")
    return {"predictions": [{"as_of_ns": t, "models": outputs[t]} for t in points if outputs[t]],
            "warnings": warnings}
