# Kronos checkpoints

The gateway uses the pretrained [Kronos-mini](https://huggingface.co/NeoQuasar/Kronos-mini)
and [Kronos-Tokenizer-2k](https://huggingface.co/NeoQuasar/Kronos-Tokenizer-2k)
checkpoints from the [Kronos project](https://github.com/shiyu-coder/Kronos).
The upstream project and model cards identify their license as MIT. Consult the
upstream cards for training data and intended use.

SHA-256 checksums of the bundled files

| File | SHA-256 |
| --- | --- |
| `kronos-mini.safetensors` | `A7D5F37E2E9FBD9891F7D7D4F72574512DD1F704FEE14223E0A8CD0FBF54197C` |
| `tokenizer-2k.safetensors` | `B97EC46B3B72160509E289183EAF7BDF5F0DAC5BB9B49522F6D46638A99A8717` |

Set `KRONOS_WEIGHTS_DIR` to use a different directory containing these filenames.
The native implementation uses deterministic argmax decoding. Rust tests compare
tokenization, reconstruction and next-token choices with fixtures generated using
the upstream PyTorch implementation and checkpoint configurations. Full forecast
parity across instruments has not been established.
