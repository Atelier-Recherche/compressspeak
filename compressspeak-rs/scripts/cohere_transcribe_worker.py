#!/usr/bin/env python3
"""Worker Cohere Transcribe 2.x (Transformers).

Usage:
  python cohere_transcribe_worker.py \\
    --input AUDIO --output-base PATH_WITHOUT_EXT \\
    --format txt|srt|vtt|json --language fr|en|auto|... \\
    --model-dir LOCAL_OR_HF_ID --transcript-mode verbatim|clean \\
    [--download-only] [--install-check]
"""
from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path


SUPPORTED_LANGS = {
    "ar",
    "de",
    "el",
    "en",
    "es",
    "fr",
    "it",
    "ja",
    "ko",
    "nl",
    "pl",
    "pt",
    "vi",
    "zh",
}

LANG_ALIASES = {
    "auto": None,
    "": None,
    "french": "fr",
    "english": "en",
    "german": "de",
    "spanish": "es",
    "italian": "it",
    "portuguese": "pt",
    "dutch": "nl",
    "polish": "pl",
    "greek": "el",
    "arabic": "ar",
    "chinese": "zh",
    "japanese": "ja",
    "korean": "ko",
    "vietnamese": "vi",
}


def normalize_language(raw: str | None):
    if raw is None:
        return None
    key = raw.strip().lower()
    if key in LANG_ALIASES:
        return LANG_ALIASES[key]
    if key in SUPPORTED_LANGS:
        return key
    # Unknown → let the model detect
    return None


def format_ts_srt(ms: int) -> str:
    h = ms // 3_600_000
    m = (ms % 3_600_000) // 60_000
    s = (ms % 60_000) // 1_000
    milli = ms % 1_000
    return f"{h:02d}:{m:02d}:{s:02d},{milli:03d}"


def format_ts_vtt(ms: int) -> str:
    h = ms // 3_600_000
    m = (ms % 3_600_000) // 60_000
    s = (ms % 60_000) // 1_000
    milli = ms % 1_000
    return f"{h:02d}:{m:02d}:{s:02d}.{milli:03d}"


def words_to_segments(chunks: list[dict], gap_s: float = 0.6) -> list[dict]:
    """Group word chunks into phrase-like segments for SRT/VTT/JSON."""
    segments: list[dict] = []
    cur_text: list[str] = []
    cur_start: float | None = None
    cur_end: float | None = None

    def flush():
        nonlocal cur_text, cur_start, cur_end
        if not cur_text or cur_start is None or cur_end is None:
            cur_text, cur_start, cur_end = [], None, None
            return
        text = " ".join(cur_text).strip()
        if text:
            segments.append(
                {
                    "start": cur_start,
                    "stop": max(cur_end, cur_start),
                    "text": text,
                }
            )
        cur_text, cur_start, cur_end = [], None, None

    for ch in chunks:
        text = (ch.get("text") or "").strip()
        ts = ch.get("timestamp") or (None, None)
        if not text or ts[0] is None or ts[1] is None:
            continue
        start, end = float(ts[0]), float(ts[1])
        if cur_end is not None and start - cur_end > gap_s:
            flush()
        if cur_start is None:
            cur_start = start
        cur_end = end
        cur_text.append(text)
        # Break on sentence punctuation
        if text.endswith((".", "!", "?", "…", "。", "！", "？")):
            flush()
    flush()
    return segments


def serialize_vibe_json(segments: list[dict]) -> str:
    lines = ["["]
    for i, seg in enumerate(segments):
        text_esc = json.dumps(seg.get("text", ""), ensure_ascii=False)
        start = float(seg.get("start", 0.0))
        stop = float(seg.get("stop", 0.0))
        lines.append("\t{")
        lines.append(f'\t\t"start": {start},')
        lines.append(f'\t\t"stop": {stop},')
        lines.append(f'\t\t"text": {text_esc}')
        lines.append("\t}" + ("," if i + 1 < len(segments) else ""))
    lines.append("]")
    lines.append("")
    return "\n".join(lines)


def write_output(
    out_base: Path,
    fmt: str,
    plain: str,
    segments: list[dict],
) -> Path:
    result = out_base.with_suffix(f".{fmt}")
    result.parent.mkdir(parents=True, exist_ok=True)
    plain = (plain or "").strip()

    if fmt == "txt":
        body = (plain + "\n") if plain else "\n"
    elif fmt == "json":
        if segments:
            body = serialize_vibe_json(segments)
        elif plain:
            body = serialize_vibe_json(
                [{"start": 0.0, "stop": 0.0, "text": plain}]
            )
        else:
            body = "[]\n"
    elif fmt == "srt":
        if segments:
            parts = []
            for i, seg in enumerate(segments, 1):
                a = int(round(float(seg["start"]) * 1000))
                b = int(round(float(seg["stop"]) * 1000))
                parts.append(
                    f"{i}\n{format_ts_srt(a)} --> {format_ts_srt(b)}\n{seg['text'].strip()}\n"
                )
            body = "\n".join(parts)
        elif plain:
            body = f"1\n00:00:00,000 --> 00:59:59,000\n{plain}\n"
        else:
            body = ""
    elif fmt == "vtt":
        if segments:
            parts = ["WEBVTT", ""]
            for seg in segments:
                a = int(round(float(seg["start"]) * 1000))
                b = int(round(float(seg["stop"]) * 1000))
                parts.append(
                    f"{format_ts_vtt(a)} --> {format_ts_vtt(b)}\n{seg['text'].strip()}\n"
                )
            body = "\n".join(parts) + "\n"
        elif plain:
            body = f"WEBVTT\n\n00:00:00.000 --> 00:59:59.000\n{plain}\n"
        else:
            body = "WEBVTT\n\n"
    else:
        print(f"format inconnu: {fmt}", file=sys.stderr)
        raise SystemExit(2)

    result.write_text(body, encoding="utf-8")
    return result


def install_check() -> int:
    missing = []
    try:
        import torch  # noqa: F401
    except ImportError:
        missing.append("torch")
    try:
        import transformers  # noqa: F401
    except ImportError:
        missing.append("transformers")
    try:
        import soundfile  # noqa: F401
    except ImportError:
        missing.append("soundfile")
    try:
        import huggingface_hub  # noqa: F401
    except ImportError:
        missing.append("huggingface_hub")
    if missing:
        print("MISSING:" + ",".join(missing), file=sys.stderr)
        return 3
    print("OK")
    return 0


def download_model(repo_id: str, local_dir: Path) -> int:
    try:
        from huggingface_hub import snapshot_download
    except ImportError as e:
        print(f"huggingface_hub manquant: {e}", file=sys.stderr)
        return 3
    local_dir.mkdir(parents=True, exist_ok=True)
    print(f"DOWNLOAD {repo_id} → {local_dir}", flush=True)
    path = snapshot_download(
        repo_id=repo_id,
        local_dir=str(local_dir),
    )
    print(f"OK {path}", flush=True)
    return 0


def transcribe(
    audio: Path,
    out_base: Path,
    fmt: str,
    language: str | None,
    model_dir: str,
    transcript_mode: str,
) -> int:
    try:
        from transformers import AutoModelForSpeechSeq2Seq, AutoProcessor
    except ImportError as e:
        print(f"transformers non installé: {e}", file=sys.stderr)
        return 3

    if not audio.is_file():
        print(f"fichier introuvable: {audio}", file=sys.stderr)
        return 4

    lang = normalize_language(language)
    mode = transcript_mode if transcript_mode in ("verbatim", "clean") else "verbatim"
    want_ts = fmt in ("json", "srt", "vtt")

    print(f"LOAD {model_dir}", flush=True)
    processor = AutoProcessor.from_pretrained(model_dir)
    model = AutoModelForSpeechSeq2Seq.from_pretrained(model_dir, device_map="auto")

    inputs = processor.apply_transcription_request(
        str(audio),
        language=lang,
        transcript_mode=mode,
    ).to(model.device, dtype=model.dtype)

    gen_kwargs = {}
    if want_ts:
        gen_kwargs["return_alignment_logits"] = True

    print(f"GENERATE format={fmt} lang={lang} mode={mode}", flush=True)
    outputs = model.generate(**inputs, **gen_kwargs)

    if want_ts and hasattr(outputs, "sequences"):
        sequences = outputs.sequences
        alignment_logits = getattr(outputs, "alignment_logits", None)
    else:
        sequences = outputs
        alignment_logits = None

    decoded = processor.decode(
        sequences,
        skip_special_tokens=True,
        audio_chunk_index=inputs.get("audio_chunk_index"),
    )
    if isinstance(decoded, list):
        plain = decoded[0] if decoded else ""
    else:
        plain = str(decoded)

    segments: list[dict] = []
    if want_ts and alignment_logits is not None:
        try:
            timestamps = processor.align_word_timestamps(
                decoded if isinstance(decoded, list) else [plain],
                alignment_logits,
                inputs["attention_mask"],
                language=lang,
                audio_chunk_index=inputs.get("audio_chunk_index"),
            )
            # timestamps[0] may be dict with "chunks" or already a list
            first = timestamps[0] if isinstance(timestamps, list) else timestamps
            if isinstance(first, dict) and "chunks" in first:
                chunks = first["chunks"]
            elif isinstance(first, list):
                chunks = first
            else:
                chunks = []
            segments = words_to_segments(chunks)
        except Exception as e:
            print(f"WARN align_word_timestamps: {e}", file=sys.stderr)

    result = write_output(out_base, fmt, plain, segments)
    print(f"OK {result}", flush=True)
    return 0


def main() -> int:
    p = argparse.ArgumentParser()
    p.add_argument("--input")
    p.add_argument("--output-base")
    p.add_argument("--format", default="txt")
    p.add_argument("--language", default="auto")
    p.add_argument("--model-dir", default="")
    p.add_argument("--transcript-mode", default="verbatim")
    p.add_argument("--repo-id", default="")
    p.add_argument("--download-only", action="store_true")
    p.add_argument("--install-check", action="store_true")
    args = p.parse_args()

    if args.install_check:
        return install_check()

    if args.download_only:
        if not args.repo_id or not args.model_dir:
            print("--repo-id et --model-dir requis pour --download-only", file=sys.stderr)
            return 2
        return download_model(args.repo_id, Path(args.model_dir))

    if not args.input or not args.output_base or not args.model_dir:
        print("--input, --output-base et --model-dir requis", file=sys.stderr)
        return 2

    return transcribe(
        Path(args.input),
        Path(args.output_base),
        args.format.lower().strip(),
        args.language,
        args.model_dir,
        args.transcript_mode,
    )


if __name__ == "__main__":
    raise SystemExit(main())
