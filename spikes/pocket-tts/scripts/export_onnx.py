"""Export Kyutai Pocket TTS (pocket-tts 4.0.1 weights) to ONNX for a Rust runtime.

Two graphs:
  flow_lm.onnx      text/latent -> next latent + EOS logit, explicit per-layer KV cache,
                    LSD sampling head fused in (noise is an input, so the caller owns the RNG).
  mimi_decoder.onnx latents -> 24 kHz audio, streaming, all state as fixed-size inputs/outputs.

Explicit KV caches and a sliding-window Mimi state follow the approach of PocketTTS.cpp's
export_onnx.py (VolgaGerm, MIT) and KevinAHM's pocket-tts ONNX export; the graphs here are
written from scratch against the pocket-tts 4.0.1 modules.
"""

import argparse
import json
import math
from pathlib import Path

import numpy as np
import torch
import torch.nn as nn
import torch.nn.functional as F
from safetensors.torch import save_file

from pocket_tts import TTSModel
from pocket_tts.models.model_state import _import_model_state
from pocket_tts.modules.conv import StreamingConv1d, StreamingConvTranspose1d
from pocket_tts.modules.seanet import SEANetResnetBlock

OPSET = 17


def rope_freqs(dim_per_head: int, max_period: float) -> torch.Tensor:
    ds = torch.arange(dim_per_head // 2, dtype=torch.float32)
    return torch.exp(ds * (-math.log(max_period) * 2 / dim_per_head))


def apply_rope(x: torch.Tensor, pos: torch.Tensor, freqs: torch.Tensor) -> torch.Tensor:
    """x [B, H, T, D], pos float [T]. Same pairing as pocket_tts.modules.rope (interleaved)."""
    b, h, t, d = x.shape
    ang = pos[:, None] * freqs[None, :]
    cos, sin = torch.cos(ang), torch.sin(ang)
    x = x.reshape(b, h, t, d // 2, 2)
    xr, xi = x[..., 0], x[..., 1]
    out = torch.stack([xr * cos - xi * sin, xr * sin + xi * cos], dim=-1)
    return out.reshape(b, h, t, d)


def attention(layer, x, past_k, past_v, pos_q, k_valid_bias, freqs):
    """One transformer layer (pre-norm) on x [1, T, C] with explicit past K/V [1, H, P, D]."""
    attn = layer.self_attn
    h, d = attn.num_heads, attn.dim_per_head
    b, t, _ = x.shape
    y = layer.norm1(x)
    qkv = attn.in_proj(y).reshape(b, t, 3, h, d)
    q = qkv[:, :, 0].transpose(1, 2)
    k = qkv[:, :, 1].transpose(1, 2)
    v = qkv[:, :, 2].transpose(1, 2)
    q = apply_rope(q, pos_q, freqs)
    k = apply_rope(k, pos_q, freqs)
    k_all = torch.cat([past_k, k], dim=2)
    v_all = torch.cat([past_v, v], dim=2)
    scores = torch.matmul(q, k_all.transpose(-1, -2)) * (1.0 / math.sqrt(d)) + k_valid_bias
    o = torch.matmul(torch.softmax(scores, dim=-1), v_all)
    o = o.transpose(1, 2).reshape(b, t, h * d)
    x = x + layer.layer_scale_1(attn.out_proj(o))
    y = layer.norm2(x)
    x = x + layer.layer_scale_2(layer.linear2(F.gelu(layer.linear1(y), approximate="tanh")))
    return x, k_all, v_all


class FlowLM(nn.Module):
    """Inputs: token_ids [1,T] i64, latent_in [1,S,32] (NaN = BOS), noise [1,32] (N(0, temp)),
    past_key_i / past_value_i [1,H,P,D]. Outputs: latent [1,32] (fed back as latent_in),
    audio_latent [1,32] (de-normalised, for the Mimi decoder), eos_logit [1,1], present_*.
    De-normalising here keeps the Mimi decoder free of per-model statistics, so one decoder
    file can serve every language and size."""

    def __init__(self, tts: TTSModel, decode_steps: int = 1):
        super().__init__()
        fl = tts.flow_lm
        assert fl.conditioner.proj is None and fl.z_proj is None and fl.flow_type == "lsd"
        self.embed = fl.conditioner.embed
        self.bos_emb = fl.bos_emb
        self.input_linear = fl.input_linear
        self.layers = fl.transformer.layers
        self.out_norm = fl.out_norm
        self.out_eos = fl.out_eos
        self.flow_net = fl.flow_net
        self.decode_steps = decode_steps
        self.register_buffer("emb_std", fl.emb_std.clone())
        self.register_buffer("emb_mean", fl.emb_mean.clone())
        a = self.layers[0].self_attn
        assert a.num_kv_heads == a.num_heads and a.attn_dim == a.embed_dim
        self.register_buffer("freqs", rope_freqs(a.dim_per_head, fl.transformer.rope.max_period))

    def forward(self, token_ids, latent_in, noise, *past):
        text = self.embed(token_ids)
        seq = torch.where(torch.isnan(latent_in), self.bos_emb, latent_in)
        x = torch.cat([text, self.input_linear(seq)], dim=1)
        n = x.shape[1]
        p = past[0].shape[2]
        pos_q = torch.arange(n, dtype=torch.int64) + p
        pos_k = torch.arange(p + n, dtype=torch.int64)
        visible = pos_k[None, :] <= pos_q[:, None]
        bias = torch.where(visible, torch.zeros((), dtype=torch.float32),
                           torch.full((), float("-inf"), dtype=torch.float32))
        posf = pos_q.to(torch.float32)
        presents = []
        for i, layer in enumerate(self.layers):
            x, k_all, v_all = attention(layer, x, past[2 * i], past[2 * i + 1], posf, bias, self.freqs)
            presents += [k_all, v_all]
        x = self.out_norm(x)
        c = x[:, -1]
        eos_logit = self.out_eos(c)
        cur = noise
        for i in range(self.decode_steps):
            s = torch.full_like(noise[..., :1], i / self.decode_steps)
            t = torch.full_like(noise[..., :1], (i + 1) / self.decode_steps)
            cur = cur + self.flow_net(c, s, t, cur) / self.decode_steps
        return (cur, cur * self.emb_std + self.emb_mean, eos_logit, *presents)


def conv_state_len(m) -> int:
    if isinstance(m, StreamingConv1d):
        return m._effective_kernel_size - m._stride
    return m._kernel_size - m._stride


class MimiDecoder(nn.Module):
    """Streaming Mimi decoder. Inputs: latent [1,N,32] (audio_latent of the flow LM),
    offset [1] i64 = 200 Hz frames decoded so far (16 per latent), then the states listed in
    self.state_specs. Outputs: audio [1,1,1920*N] and the new states in the same order."""

    def __init__(self, tts: TTSModel, window: int):
        super().__init__()
        mimi = tts.mimi
        self.output_proj = mimi.quantizer.output_proj
        self.upsample = mimi.upsample.convtr
        pt = mimi.decoder_transformer
        assert pt.input_proj is None and isinstance(pt.output_projs[0], nn.Identity)
        self.tlayers = pt.transformer.layers
        self.context = pt.transformer.context or self.tlayers[0].self_attn.context
        self.window = window
        a = self.tlayers[0].self_attn
        self.register_buffer("freqs", rope_freqs(a.dim_per_head, pt.transformer.rope.max_period))
        self.seanet = mimi.decoder.model
        # Ordered state layout: (name, shape)
        specs = [("upsample_partial", (1, self.upsample.convtr.out_channels, conv_state_len(self.upsample)))]
        for i, _ in enumerate(self.tlayers):
            shape = (1, a.num_heads, window, a.dim_per_head)
            specs += [(f"attn{i}_k", shape), (f"attn{i}_v", shape)]
        self.conv_modules = []
        for idx, layer in enumerate(self.seanet):
            subs = [layer] if not isinstance(layer, SEANetResnetBlock) else list(layer.block)
            for j, m in enumerate(subs):
                if isinstance(m, (StreamingConv1d, StreamingConvTranspose1d)) and conv_state_len(m) > 0:
                    ch = m.conv.in_channels if isinstance(m, StreamingConv1d) else m.convtr.out_channels
                    specs.append((f"seanet{idx}_{j}", (1, ch, conv_state_len(m))))
        self.state_specs = specs

    @staticmethod
    def _conv(m, x, prev):
        if prev is None:
            return m.conv(x), None
        x = torch.cat([prev, x], dim=-1)
        return m.conv(x), x[..., -prev.shape[-1]:]

    @staticmethod
    def _convtr(m, x, partial):
        y = m.convtr(x)
        pt = partial.shape[-1]
        head = y[..., :pt] + partial
        tail = y[..., -pt:]
        if m.convtr.bias is not None:
            tail = tail - m.convtr.bias[:, None]
        return torch.cat([head, y[..., pt:-pt]], dim=-1), tail

    def forward(self, latent, offset, *states):
        st = dict(zip([n for n, _ in self.state_specs], states))
        out = {}
        x = self.output_proj(latent.transpose(1, 2))
        x, out["upsample_partial"] = self._convtr(self.upsample, x, st["upsample_partial"])
        # Transformer at 200 Hz with a sliding window of past keys.
        x = x.transpose(1, 2)
        t = x.shape[1]
        w = self.window
        pos_q = offset + torch.arange(t, dtype=torch.int64)
        pos_k = offset - w + torch.arange(w + t, dtype=torch.int64)
        delta = pos_q[:, None] - pos_k[None, :]
        visible = (pos_k[None, :] >= 0) & (delta >= 0) & (delta < self.context)
        bias = torch.where(visible, torch.zeros((), dtype=torch.float32),
                           torch.full((), float("-inf"), dtype=torch.float32))
        posf = pos_q.to(torch.float32)
        for i, layer in enumerate(self.tlayers):
            x, k_all, v_all = attention(layer, x, st[f"attn{i}_k"], st[f"attn{i}_v"], posf, bias, self.freqs)
            out[f"attn{i}_k"] = k_all[:, :, -w:]
            out[f"attn{i}_v"] = v_all[:, :, -w:]
        x = x.transpose(1, 2)
        for idx, layer in enumerate(self.seanet):
            if isinstance(layer, SEANetResnetBlock):
                v = x
                for j, m in enumerate(layer.block):
                    if isinstance(m, StreamingConv1d):
                        key = f"seanet{idx}_{j}"
                        v, new = self._conv(m, v, st.get(key))
                        if new is not None:
                            out[key] = new
                    else:
                        v = m(v)
                x = x + v
            elif isinstance(layer, StreamingConv1d):
                key = f"seanet{idx}_0"
                x, new = self._conv(layer, x, st.get(key))
                if new is not None:
                    out[key] = new
            elif isinstance(layer, StreamingConvTranspose1d):
                key = f"seanet{idx}_0"
                x, out[key] = self._convtr(layer, x, st[key])
            else:
                x = layer(x)
        return (x, *[out[n] for n, _ in self.state_specs])


def export(model, args, path, input_names, output_names, dynamic_axes):
    with torch.no_grad():
        torch.onnx.export(model, args, str(path), input_names=input_names, output_names=output_names,
                          dynamic_axes=dynamic_axes, opset_version=OPSET, do_constant_folding=True,
                          dynamo=False)
    print(f"  {path.name}: {path.stat().st_size / 1e6:.1f} MB")


def export_voice(tts: TTSModel, src: Path, dst: Path, f16: bool = False):
    """Voice state (KV cache of the voice prompt) in the flow LM's past layout [1,H,P,D] per layer."""
    state = _import_model_state(src, torch.device("cpu"))
    tensors = {}
    for i in range(len(tts.flow_lm.transformer.layers)):
        s = state[f"transformer.layers.{i}.self_attn"]
        cache = s["cache"]
        n = int(s["offset"].item())
        assert int(s["pad"].item()) == 0 and not torch.isnan(cache[:, :, :n]).any()
        k = cache[0, :, :n].permute(0, 2, 1, 3).contiguous()
        v = cache[1, :, :n].permute(0, 2, 1, 3).contiguous()
        # fp16 storage halves the files; the engine widens to f32 (verified: 2-3e-5 latent error).
        tensors[f"past_key_{i}"] = k.half() if f16 else k
        tensors[f"past_value_{i}"] = v.half() if f16 else v
    save_file(tensors, str(dst), metadata={"frames": str(n)})


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--variant", default="german")
    ap.add_argument("--out", required=True)
    ap.add_argument("--voices", default="juergen")
    ap.add_argument("--window", type=int, default=250)
    ap.add_argument("--config", required=True, help="pocket-tts yaml with local weights")
    ap.add_argument("--emb-dir", required=True, help="folder with the voice embeddings of the variant")
    ap.add_argument("--voice-f16", action="store_true")
    ap.add_argument("--lang", default="de")
    ap.add_argument("--source", default=None)
    ap.add_argument("--voice-meta", default=None, help="json: {id: {name, gender}}")
    args = ap.parse_args()

    emb_dir = Path(args.emb_dir)
    config_path = args.config
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    torch.set_num_threads(4)
    tts = TTSModel.load_model(config=config_path)
    tts.eval()
    for p in tts.parameters():
        p.requires_grad_(False)

    fl = FlowLM(tts).eval()
    n_layers = len(fl.layers)
    a = fl.layers[0].self_attn
    h, d = a.num_heads, a.dim_per_head
    past = []
    names_in = ["token_ids", "latent_in", "noise"]
    names_out = ["latent", "audio_latent", "eos_logit"]
    dyn = {"token_ids": {1: "text_len"}, "latent_in": {1: "latent_len"}}
    for i in range(n_layers):
        past += [torch.randn(1, h, 7, d), torch.randn(1, h, 7, d)]
        names_in += [f"past_key_{i}", f"past_value_{i}"]
        names_out += [f"present_key_{i}", f"present_value_{i}"]
        for nm in (f"past_key_{i}", f"past_value_{i}"):
            dyn[nm] = {2: "past_len"}
        for nm in (f"present_key_{i}", f"present_value_{i}"):
            dyn[nm] = {2: "total_len"}
    dummy = (torch.tensor([[5, 6, 7]], dtype=torch.int64), torch.randn(1, 2, 32), torch.randn(1, 32), *past)
    export(fl, dummy, out / "flow_lm.onnx", names_in, names_out, dyn)

    md = MimiDecoder(tts, args.window).eval()
    states = [torch.zeros(s) for _, s in md.state_specs]
    names_in = ["latent", "offset"] + [f"in_{n}" for n, _ in md.state_specs]
    names_out = ["audio"] + [f"out_{n}" for n, _ in md.state_specs]
    dyn = {"latent": {1: "frames"}, "audio": {2: "samples"}}
    export(md, (torch.randn(1, 2, 32), torch.tensor([32], dtype=torch.int64), *states),
           out / "mimi_decoder.onnx", names_in, names_out, dyn)

    voices_dir = out / "voices"
    voices_dir.mkdir(exist_ok=True)
    for v in args.voices.split(","):
        export_voice(tts, emb_dir / f"{v}.safetensors", voices_dir / f"{v}.safetensors", args.voice_f16)

    cfg = tts.config
    voice_meta = json.loads(Path(args.voice_meta).read_text(encoding="utf-8")) if args.voice_meta else {}
    meta = {
        "format": 1,
        "language": args.lang,
        "source": args.source or f"kyutai/pocket-tts {args.variant} (CC BY 4.0)",
        "sample_rate": cfg.mimi.sample_rate,
        "frame_rate": cfg.mimi.frame_rate,
        "samples_per_frame": int(cfg.mimi.sample_rate / cfg.mimi.frame_rate),
        "mimi_steps_per_latent": int(tts.mimi.encoder_frame_rate / tts.mimi.frame_rate),
        "latent_dim": tts.flow_lm.ldim,
        "num_layers": n_layers, "num_heads": h, "head_dim": d,
        "mimi_window": args.window,
        "mimi_states": [{"name": n, "shape": list(s)} for n, s in md.state_specs],
        "temperature": tts.temp,
        "eos_threshold": tts.eos_threshold,
        "min_frames_before_eos": TTSModel._MIN_FRAMES_BEFORE_EOS,
        "max_tokens_per_chunk": 50,
        "tokens_per_second_estimate": TTSModel._TOKENS_PER_SECOND_ESTIMATE,
        "gen_seconds_padding": TTSModel._GEN_SECONDS_PADDING,
        "remove_semicolons": cfg.remove_semicolons,
        "append_terminal_punctuation": cfg.append_terminal_punctuation,
        "capitalize_first_letter": cfg.capitalize_first_letter,
        "pad_with_spaces_for_short_inputs": cfg.pad_with_spaces_for_short_inputs,
        "replace_characters": cfg.replace_characters,
        "fade_in_samples": cfg.mimi.sample_rate // 200,
        "voices": [dict(id=v, **(voice_meta.get(v) or {"name": v.replace("_", " ").title(), "gender": "unknown"}))
                   for v in args.voices.split(",")],
    }
    (out / "config.json").write_text(json.dumps(meta, indent=1, ensure_ascii=False), encoding="utf-8")
    print("  config.json, voices:", args.voices)


if __name__ == "__main__":
    main()
