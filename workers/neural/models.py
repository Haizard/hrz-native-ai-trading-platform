"""Small, CPU-capable neural research models. All outputs are research context."""
import math
import torch
from torch import nn
from torch.nn import functional as F

ARCHITECTURES = ("cnn", "transformer", "vae", "lstm", "gru", "s4", "s4d", "mamba",
                 "jepa", "deep_clustering", "anomaly", "ohlc_encoder", "deeplob")
LENGTH = 32
HIDDEN = 32
FEATURES = 6
BOOK_FEATURES = 40

class DiagonalStateSpace(nn.Module):
    """Stable diagonal continuous-time state-space layer with exact discretization."""
    def __init__(self, width):
        super().__init__()
        self.log_decay = nn.Parameter(torch.zeros(width))
        self.input_scale = nn.Parameter(torch.ones(width))
        self.output_scale = nn.Parameter(torch.ones(width))
        self.skip = nn.Parameter(torch.ones(width))
        self.mix = nn.Linear(width, width)

    def forward(self, x):
        decay = torch.exp(-F.softplus(self.log_decay))
        state = torch.zeros_like(x[:, 0])
        outputs = []
        for step in x.unbind(1):
            state = decay * state + (1 - decay) * self.input_scale * step
            outputs.append(self.output_scale * state + self.skip * step)
        return self.mix(torch.stack(outputs, 1))

class StructuredStateSpace(nn.Module):
    """Real, stable diagonal-plus-rank-one state-space layer with bilinear discretization."""
    def __init__(self, width, state_size=8):
        super().__init__()
        self.decay = nn.Parameter(torch.zeros(width, state_size))
        self.rank = nn.Parameter(torch.randn(width, state_size) * 0.1)
        self.b = nn.Parameter(torch.randn(width, state_size) * 0.1)
        self.c = nn.Parameter(torch.randn(width, state_size) * 0.1)
        self.skip = nn.Parameter(torch.ones(width))
        self.mix = nn.Linear(width, width)

    def forward(self, x):
        a = -torch.diag_embed(F.softplus(self.decay)) - self.rank.unsqueeze(-1) * self.rank.unsqueeze(-2)
        eye = torch.eye(a.shape[-1], device=x.device, dtype=x.dtype).expand_as(a)
        left = eye - 0.5 * a
        abar = torch.linalg.solve(left, eye + 0.5 * a)
        bbar = torch.linalg.solve(left, self.b.unsqueeze(-1)).squeeze(-1)
        state = x.new_zeros((x.shape[0], x.shape[2], a.shape[-1]))
        outputs = []
        for step in x.unbind(1):
            state = torch.einsum('hij,bhj->bhi', abar, state) + step.unsqueeze(-1) * bbar
            outputs.append((state * self.c).sum(-1) + self.skip * step)
        return self.mix(torch.stack(outputs, 1))

class ResearchModel(nn.Module):
    def __init__(self, architecture):
        super().__init__()
        if architecture not in ARCHITECTURES:
            raise ValueError("unknown architecture")
        self.architecture = architecture
        features = BOOK_FEATURES if architecture == "deeplob" else FEATURES
        self.features = features
        self.input = nn.Linear(features, HIDDEN)
        if architecture in ("cnn", "vae", "anomaly", "deep_clustering"):
            self.encoder = nn.Sequential(nn.Conv1d(HIDDEN, HIDDEN, 3, padding=1),
                nn.GELU(), nn.Conv1d(HIDDEN, HIDDEN, 3, padding=1), nn.GELU())
        elif architecture in ("transformer", "jepa", "ohlc_encoder"):
            self.position = nn.Parameter(torch.zeros(1, LENGTH, HIDDEN))
            layer = nn.TransformerEncoderLayer(HIDDEN, 4, 64, dropout=0.0, batch_first=True)
            self.encoder = nn.TransformerEncoder(layer, 2, enable_nested_tensor=False)
        elif architecture in ("lstm", "gru", "deeplob"):
            if architecture == "deeplob":
                self.spatial = nn.Sequential(nn.Conv1d(1, 8, 2, stride=2), nn.ReLU(),
                    nn.Conv1d(8, 8, 2, stride=2), nn.ReLU(), nn.Flatten(),
                    nn.Linear(8 * 10, HIDDEN))
            self.encoder = (nn.GRU if architecture == "gru" else nn.LSTM)(
                HIDDEN, HIDDEN, batch_first=True)
        elif architecture == "s4d":
            self.encoder = DiagonalStateSpace(HIDDEN)
        elif architecture == "s4":
            self.encoder = StructuredStateSpace(HIDDEN)
        elif architecture == "mamba":
            if not torch.cuda.is_available():
                raise ValueError("mamba requires a CUDA worker")
            try:
                from mamba_ssm import Mamba
            except ImportError as exc:
                raise ValueError("mamba-ssm is not installed") from exc
            self.encoder = Mamba(d_model=HIDDEN, d_state=16, d_conv=4, expand=2)
        self.head = nn.Linear(HIDDEN, 2)
        self.decoder = nn.Linear(HIDDEN, LENGTH * features)
        self.log_variance = nn.Linear(HIDDEN, HIDDEN)
        self.predictor = nn.Sequential(nn.Linear(HIDDEN, HIDDEN), nn.GELU(),
                                       nn.Linear(HIDDEN, HIDDEN))
        if architecture == "deep_clustering":
            self.cluster_centers = nn.Parameter(torch.randn(4, HIDDEN) * 0.1)

    def encode(self, x):
        if self.architecture == "deeplob":
            x = self.spatial(x.reshape(-1, 1, BOOK_FEATURES)).reshape(-1, LENGTH, HIDDEN)
        else:
            x = self.input(x)
        if self.architecture in ("cnn", "vae", "anomaly", "deep_clustering"):
            x = self.encoder(x.transpose(1, 2)).transpose(1, 2)
        elif self.architecture in ("transformer", "jepa", "ohlc_encoder"):
            x = self.encoder(x + self.position)
        elif self.architecture in ("lstm", "gru", "deeplob"):
            x = self.encoder(x)[0]
        else:
            x = self.encoder(x)
        return x.mean(1)

    def loss(self, x, y, future=None):
        z = self.encode(x)
        loss = F.cross_entropy(self.head(z), y)
        if self.architecture in ("vae", "anomaly", "ohlc_encoder"):
            if self.architecture == "vae":
                logvar = self.log_variance(z).clamp(-8, 8)
                sample = z + torch.randn_like(z) * (0.5 * logvar).exp()
                loss = loss + 0.01 * (z.square() + logvar.exp() - logvar - 1).mean()
            else:
                sample = z
            if self.architecture == "ohlc_encoder":
                mask = torch.rand_like(x[:, :, :1]) < 0.2
                sample = self.encode(x.masked_fill(mask, 0))
            loss = loss + F.mse_loss(self.decoder(sample).reshape_as(x), x)
        if self.architecture == "jepa" and future is not None:
            target = self.encode(future).detach()
            loss = loss + F.smooth_l1_loss(self.predictor(z), target)
            loss = loss + 0.01 * F.relu(1 - z.std(dim=0, unbiased=False)).mean()
        if self.architecture == "deep_clustering":
            q = (1 + torch.cdist(z, self.cluster_centers).square()).reciprocal()
            q = q / q.sum(dim=1, keepdim=True)
            target = q.detach().square() / q.detach().sum(dim=0).clamp_min(1e-8)
            target = target / target.sum(dim=1, keepdim=True)
            loss = loss + 0.1 * F.kl_div(q.clamp_min(1e-8).log(), target, reduction="batchmean")
        return loss

    def outputs(self, x):
        z = self.encode(x)
        result = {"probability_up": self.head(z).softmax(-1)[:, 1]}
        if self.architecture in ("vae", "anomaly", "ohlc_encoder"):
            result["reconstruction_error"] = (self.decoder(z).reshape_as(x) - x).square().mean((1, 2))
        return z, result

def candle_features(rows):
    values = []
    previous = None
    for row in rows:
        o, h, l, c = (float(row[k]) for k in ("open", "high", "low", "close"))
        v, buy, sell = (float(row.get(k, 0)) for k in ("volume", "buy_volume", "sell_volume"))
        if not all(math.isfinite(n) for n in (o, h, l, c, v, buy, sell)) or min(o, h, l, c) <= 0 or min(v, buy, sell) < 0:
            raise ValueError("invalid candle")
        base = previous or o
        values.append([100 * math.log(p / base) for p in (o, h, l, c)] +
                      [math.log1p(v) / 10, (buy - sell) / (buy + sell + 1e-9)])
        previous = c
    return values, [float(row["close"]) for row in rows]

def book_features(rows):
    values, mids = [], []
    for row in rows:
        if "bids" not in row or "asks" not in row:
            raise ValueError("deeplob requires order-book snapshots")
        bids, asks = row["bids"], row["asks"]
        if len(bids) < 10 or len(asks) < 10:
            raise ValueError("deeplob requires ten levels per side")
        mid = (float(bids[0]["price"]) + float(asks[0]["price"])) / 2
        if not math.isfinite(mid) or mid <= 0 or float(bids[0]["price"]) >= float(asks[0]["price"]):
            raise ValueError("invalid order book")
        features = []
        for side in (bids[:10], asks[:10]):
            for level in side:
                price, qty = float(level["price"]), float(level["quantity"])
                if not math.isfinite(price + qty) or price <= 0 or qty < 0:
                    raise ValueError("invalid book level")
                features.extend([100 * math.log(price / mid), math.log1p(qty) / 10])
        values.append(features)
        mids.append(mid)
    return values, mids

def dataset(rows, architecture, horizon):
    features, prices = book_features(rows) if architecture == "deeplob" else candle_features(rows)
    x, y, future, ends = [], [], [], []
    # JEPA target windows are entirely after the input window.
    for end in range(LENGTH, len(rows) - max(horizon, LENGTH) + 1, 4):
        x.append(features[end-LENGTH:end])
        y.append(int(prices[end + horizon - 1] > prices[end - 1]))
        future.append(features[end:end+LENGTH])
        ends.append(end)
    if len(x) < 30:
        raise ValueError("at least 30 windows are required")
    return torch.tensor(x, dtype=torch.float32), torch.tensor(y), torch.tensor(future, dtype=torch.float32), ends

def fit(architecture, rows, horizon, epochs, device):
    torch.manual_seed(7)
    x, y, future, ends = dataset(rows, architecture, horizon)
    # Purge overlapping windows and targets at the chronological boundary.
    split = int(len(x) * 0.8)
    boundary = ends[split] - LENGTH
    train = [i for i in range(split) if ends[i] + max(horizon, LENGTH) <= boundary]
    if len(train) < 10 or len(x) - split < 5:
        raise ValueError("insufficient data after chronological purge")
    model = ResearchModel(architecture).to(device)
    optimizer = torch.optim.AdamW(model.parameters(), lr=0.001)
    for _ in range(epochs):
        model.train()
        for start in range(0, len(train), 32):
            ids = train[start:start+32]
            optimizer.zero_grad()
            loss = model.loss(x[ids].to(device), y[ids].to(device), future[ids].to(device))
            if not torch.isfinite(loss):
                raise ValueError("non-finite training loss")
            loss.backward()
            nn.utils.clip_grad_norm_(model.parameters(), 1.0)
            optimizer.step()
    model.eval()
    centers = None
    with torch.no_grad():
        correct = 0
        count = 0
        for start in range(split, len(x), 32):
            batch = x[start:start+32].to(device)
            _, out = model.outputs(batch)
            correct += int(((out["probability_up"] >= 0.5).cpu().long() == y[start:start+32]).sum())
            count += len(batch)
        if architecture == "deep_clustering":
            z = torch.cat([model.encode(x[train[i:i+32]].to(device)).cpu()
                           for i in range(0, len(train), 32)])
            centers = z[:min(4, len(z))].clone()
            for _ in range(20):
                labels = torch.cdist(z, centers).argmin(1)
                centers = torch.stack([z[labels == j].mean(0) if (labels == j).any()
                                       else centers[j] for j in range(len(centers))])
    return {"architecture": architecture, "state": {k: v.cpu() for k, v in model.state_dict().items()},
            "centers": centers, "train_windows": len(train), "holdout_windows": count,
            "holdout_accuracy": correct / count}

def predict(artifact, rows, device):
    architecture = artifact["architecture"]
    features, _ = book_features(rows) if architecture == "deeplob" else candle_features(rows)
    if len(features) < LENGTH:
        raise ValueError("insufficient input history")
    x = torch.tensor(features[-LENGTH:], dtype=torch.float32, device=device).unsqueeze(0)
    model = artifact.get("_model")
    if model is None:
        model = ResearchModel(architecture).to(device)
        model.load_state_dict(artifact["state"])
    model.eval()
    with torch.no_grad():
        z, outputs = model.outputs(x)
        result = {key: float(value.item()) for key, value in outputs.items()}
        if artifact.get("centers") is not None:
            distances = torch.cdist(z.cpu(), artifact["centers"])
            result["cluster"] = int(distances.argmin(1).item())
            result["cluster_distance"] = float(distances.min().item())
    return result

def predict_windows(artifact, features, ends, device):
    """Batch probabilities for windows ending at exclusive feature indices."""
    model = artifact.get("_model")
    if model is None:
        model = ResearchModel(artifact["architecture"]).to(device)
        model.load_state_dict(artifact["state"])
    model.eval()
    probabilities = []
    with torch.no_grad():
        for start in range(0, len(ends), 32):
            batch = torch.tensor([features[e-LENGTH:e] for e in ends[start:start+32]],
                                 dtype=torch.float32, device=device)
            probabilities.extend(model.outputs(batch)[1]["probability_up"].cpu().tolist())
    return probabilities

def backtest(architecture, rows, horizon, epochs, cost_bps, device):
    """Chronological holdout of a freshly fitted model, with non-overlapping trades."""
    artifact = fit(architecture, rows, horizon, epochs, device)
    x, y, _, ends = dataset(rows, architecture, horizon)
    _, prices = book_features(rows) if architecture == "deeplob" else candle_features(rows)
    split = int(len(x) * 0.8)
    model = ResearchModel(architecture).to(device)
    model.load_state_dict(artifact["state"])
    model.eval()
    equity = peak = 1.0
    drawdown = 0.0
    trades = wins = 0
    next_entry = -1
    with torch.no_grad():
        for start in range(split, len(x), 32):
            probs = model.outputs(x[start:start+32].to(device))[1]["probability_up"].cpu()
            for offset, probability in enumerate(probs):
                end = ends[start + offset]
                if end < next_entry:
                    continue
                direction = 1 if probability >= 0.5 else -1
                gross = direction * (prices[end + horizon - 1] / prices[end - 1] - 1)
                net = gross - cost_bps / 10000
                equity *= max(0.0, 1 + net)
                peak = max(peak, equity)
                drawdown = max(drawdown, 1 - equity / peak)
                trades += 1
                wins += int(net > 0)
                next_entry = end + horizon
    return {"architecture": architecture, "holdout_accuracy": artifact["holdout_accuracy"],
            "train_windows": artifact["train_windows"], "holdout_windows": artifact["holdout_windows"],
            "trades": trades, "win_rate": wins / trades if trades else 0,
            "net_return_pct": (equity - 1) * 100, "max_drawdown_pct": drawdown * 100,
            "round_trip_cost_bps": cost_bps}
