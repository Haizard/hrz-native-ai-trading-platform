"""Run with: python -m unittest discover -s workers/neural -p 'test_*.py'."""
import math
import os
import unittest
import torch
from models import ARCHITECTURES, backtest, fit, predict

def candles(n=400):
    return [{"symbol": "TEST", "open_time": i + 1,
             "open": 100 + i * 0.01 + math.sin(i / 5),
             "high": 101 + i * 0.01 + math.sin(i / 5),
             "low": 99 + i * 0.01 + math.sin(i / 5),
             "close": 100 + i * 0.01 + math.sin(i / 5),
             "volume": 10 + i % 7, "buy_volume": 5, "sell_volume": 4}
            for i in range(n)]

def books(n=400):
    result = []
    for i in range(n):
        mid = 100 + i * 0.01 + math.sin(i / 5)
        result.append({"symbol": "TEST", "timestamp": i + 1,
            "bids": [{"price": mid - (j + 1) * 0.01, "quantity": 10 + j} for j in range(10)],
            "asks": [{"price": mid + (j + 1) * 0.01, "quantity": 12 + j} for j in range(10)]})
    return result

class NeuralModelsTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        torch.set_num_threads(1)

    def test_cpu_train_and_predict(self):
        for architecture in ARCHITECTURES:
            if architecture == "mamba":
                continue
            with self.subTest(architecture=architecture):
                rows = books() if architecture == "deeplob" else candles()
                model = fit(architecture, rows, horizon=4, epochs=1, device="cpu")
                output = predict(model, rows, "cpu")
                self.assertGreater(model["holdout_windows"], 0)
                self.assertTrue(0 <= output["probability_up"] <= 1)
                if architecture == "deep_clustering":
                    self.assertIn("cluster", output)

    def test_rejects_missing_depth(self):
        with self.assertRaises(ValueError):
            fit("deeplob", candles(), horizon=1, epochs=1, device="cpu")

    def test_holdout_backtest(self):
        report = backtest("cnn", candles(), horizon=4, epochs=1, cost_bps=10, device="cpu")
        self.assertGreater(report["trades"], 0)
        self.assertGreaterEqual(report["max_drawdown_pct"], 0)
        self.assertEqual(report["round_trip_cost_bps"], 10)

    def test_mamba_requires_cuda(self):
        if not torch.cuda.is_available():
            with self.assertRaises(ValueError):
                fit("mamba", candles(), horizon=1, epochs=1, device="cpu")

    @unittest.skipUnless(os.environ.get("NEURAL_VALIDATE_CUDA") == "1", "CUDA validation not requested")
    def test_cuda_mamba_training(self):
        self.assertTrue(torch.cuda.is_available(), "CUDA device is required")
        import mamba_ssm  # noqa: F401
        artifact = fit("mamba", candles(), horizon=4, epochs=1, device="cuda")
        self.assertTrue(0 <= predict(artifact, candles(), "cuda")["probability_up"] <= 1)

if __name__ == "__main__":
    unittest.main()
