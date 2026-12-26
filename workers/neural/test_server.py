"""Worker service tests using temporary artifacts and synthetic data."""
import os
import tempfile
import time
import unittest
import torch
from test_models import candles

_TEMP = tempfile.TemporaryDirectory()
os.environ["NEURAL_WORKER_TOKEN"] = "test-only-token"
os.environ["NEURAL_MODEL_DIR"] = _TEMP.name
os.environ["NEURAL_DEVICE"] = "cpu"
import server

class WorkerTest(unittest.TestCase):
    def test_checkpoint_replay_respects_training_time(self):
        torch.set_num_threads(1)
        rows = candles()
        result = server.train({"source": "replay-test", "symbol": "TEST", "timeframe": "1m",
            "architectures": ["cnn"], "epochs": 1, "horizon": 4,
            "as_of_ns": time.time_ns(), "candles": rows, "books": []})
        trained = result["models"][0]["trained_at_ns"]
        replay = server.replay({"source": "replay-test", "symbol": "TEST", "architectures": ["cnn"],
            "mode": "checkpoints", "as_of_ns": trained + 1,
            "decision_times": [trained - 1, trained + 1], "books": [],
            "frames": [{"timeframe": "1m", "duration_ns": 1, "candles": rows}]})
        self.assertFalse(replay["warnings"])
        self.assertEqual([p["as_of_ns"] for p in replay["predictions"]], [trained + 1])

    def test_walk_forward_replay_is_point_in_time(self):
        torch.set_num_threads(1)
        rows = candles(550)
        req = {"source": "test", "symbol": "TEST", "architectures": ["cnn"],
               "mode": "walk_forward", "epochs": 1, "horizon": 4,
               "min_history": 400, "retrain_every": 100, "as_of_ns": 551,
               "decision_times": list(range(420, 520)), "books": [],
               "frames": [{"timeframe": "15m", "duration_ns": 1, "candles": rows}]}
        result = server.replay(req)
        self.assertTrue(result["predictions"])
        self.assertFalse(result["warnings"])
        self.assertTrue(all(m["trained_at_ns"] < p["as_of_ns"]
                            for p in result["predictions"] for m in p["models"]))
        first = result["predictions"][0]["models"][0]["probability_up"]
        rows[-1]["close"] *= 2
        second = server.replay(req)["predictions"][0]["models"][0]["probability_up"]
        self.assertAlmostEqual(first, second, places=6)

    def test_training_and_point_in_time_inference(self):
        torch.set_num_threads(1)
        rows = candles()
        req = {"source": "test", "symbol": "TEST", "timeframe": "15m",
               "architectures": ["cnn"], "epochs": 1, "horizon": 4,
               "as_of_ns": time.time_ns(), "candles": rows, "books": []}
        result = server.train(req)
        self.assertNotIn("error", result["models"][0])
        trained = result["models"][0]["trained_at_ns"]
        frame = {"timeframe": "15m", "candles": rows[-33:]}
        prediction = {"source": "test", "symbol": "TEST", "as_of_ns": trained,
                      "frames": [frame], "books": []}
        self.assertEqual(len(server.inference(prediction)["models"]), 1)
        prediction["as_of_ns"] = trained - 1
        self.assertEqual(server.inference(prediction)["models"], [])
        prediction["as_of_ns"] = trained
        prediction["source"] = "other"
        self.assertEqual(server.inference(prediction)["models"], [])

    def test_backtest_does_not_publish(self):
        req = {"source": "test", "symbol": "TEST", "timeframe": "1h",
               "architectures": ["cnn"], "epochs": 1, "horizon": 4,
               "as_of_ns": time.time_ns(), "candles": candles(), "books": []}
        before = set(server.ROOT.glob("*.pt"))
        result = server.evaluate(req)
        self.assertGreater(result["models"][0]["trades"], 0)
        self.assertEqual(before, set(server.ROOT.glob("*.pt")))

if __name__ == "__main__":
    unittest.main()
