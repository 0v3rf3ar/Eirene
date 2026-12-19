#!/usr/bin/env python3
"""Measure reported cache reads across configured Eirene providers. Offline by default."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import uuid

RELEASE = Path(__file__).resolve().parents[1] / "target/release" / ("eirene.exe" if os.name == "nt" else "eirene")


def aggregate(turns):
    """Only combine complete meters. Missing cache counts must never become zero hits."""
    if not turns or not all(t.get("input_reported") and type(t.get("input_tokens")) is int
                            and t["input_tokens"] > 0 for t in turns):
        return {}
    total = sum(t["input_tokens"] for t in turns)
    if not all(t.get("cache_reported") and type(t.get("cached_input_tokens")) is int
               and 0 <= t["cached_input_tokens"] <= t["input_tokens"] for t in turns):
        return {"input": total}
    cached = sum(t["cached_input_tokens"] for t in turns)
    return dict(input=total, cached=cached, uncached=total-cached, hit_pct=100*cached/total)


def history():
    home = Path(os.environ.get("EIRENE_HOME") or Path.home()/".local/share/eirene").expanduser()
    groups = {}
    for path in (home/"sessions").glob("*.jsonl"):
        if path.is_symlink():
            continue
        with path.open("rb") as stream:
            for line in stream:
                if b'turn_status' not in line:
                    continue
                try:
                    record = json.loads(line)
                except (ValueError, UnicodeError):
                    continue
                if isinstance(record, dict) and record.get("t") == "turn_status" and record.get("input_reported"):
                    groups.setdefault((record.get("provider"), record.get("model")), []).append(record)
    return groups


def questions():
    # A new dataset per run prevents an earlier benchmark from warming the same text.
    seed = uuid.uuid4().hex[:8]
    records = {i: uuid.uuid4().hex[:8] for i in range(160)}
    table = "\n".join(f"Item {i:03d} has reference {v}." for i, v in records.items())
    for n, index in enumerate((31, 83, 142)):
        prefix = f"Synthetic inventory {seed}. Keep this table for follow-up questions.\n{table}\n" if not n else ""
        yield (prefix + f"What is the reference for item {index:03d}? Reply only with its eight characters. Do not use tools.",
               records[index])


def live(binary, provider, model, tasks, turns):
    session = None
    with tempfile.TemporaryDirectory(prefix="eirene-cache-") as work:
        for prompt, expected in tasks:
            args = [binary, "--provider", provider, "--model", model, "--sandbox", "read-only",
                    "--tools", "read", "--max-steps", "2", "--timeout", "90", "--json"]
            if session:
                args.extend(["--resume", session])
            proc = subprocess.run([*args, "-p", prompt], cwd=work, capture_output=True,
                                  stdin=subprocess.DEVNULL, timeout=110)
            if proc.returncode:
                raise ValueError(f"CLI exit {proc.returncode} on turn {len(turns)+1}")
            data = json.loads(proc.stdout)
            if data.get("provider") != provider or data.get("model") != model:
                raise ValueError("provider or model changed")
            if not data.get("session") or (session and data["session"] != session):
                raise ValueError("session continuity failed")
            session = data["session"]
            if expected not in data.get("output", "").lower() or data.get("tool_calls"):
                raise ValueError(f"unexpected answer or tool use on turn {len(turns)+1}")
            turns.append({k: data.get(k) for k in ("input_tokens", "input_reported", "cached_input_tokens",
                          "cache_reported", "cache_write_tokens", "output_tokens", "request_count", "retry_count")})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", default=str(RELEASE) if RELEASE.exists() else "eirene")
    parser.add_argument("--live", action="store_true", help="send three potentially billable prompts per provider")
    parser.add_argument("--provider", action="append", help="configured provider ID, repeatable")
    parser.add_argument("--json", action="store_true", help="print numeric reports as JSON")
    args = parser.parse_args()
    binary = shutil.which(args.binary)
    if not binary:
        parser.error("build eirene or pass --binary PATH")
    binary = str(Path(binary).resolve())
    listing = subprocess.run([binary, "--configured-providers", "--json"], capture_output=True)
    if listing.returncode:
        parser.error("could not list configured providers")
    providers = json.loads(listing.stdout)["data"]
    if args.provider:
        providers = [p for p in providers if p["provider"] in args.provider]
        unknown = set(args.provider) - {p["provider"] for p in providers}
        if unknown:
            parser.error("not configured: " + ", ".join(sorted(unknown)))
    if not providers:
        parser.error("no configured providers")
    saved = {} if args.live else history()
    tasks = list(questions()) if args.live else []
    results = []
    failed = False
    if not args.json:
        print("Live session per model" if args.live else "Saved usage for configured models (offline)")
        print(f"{'Provider':16} {'Model':24} Turns    Input   Cached Uncached     Hit  Follow-up")
    for p in providers:
        name, model = p["provider"], p.get("model")
        turns = saved.get((name, model), [])
        status = "ok"
        if args.live:
            if not p.get("supported") or not model:
                status = "unsupported or missing model"
            else:
                try:
                    live(binary, name, model, tasks, turns)
                except (OSError, ValueError, subprocess.TimeoutExpired) as error:
                    status = str(error) if isinstance(error, ValueError) else type(error).__name__
        elif not turns:
            status = "no saved usage"
        valid = status == "ok"
        failed |= args.live and not valid
        totals = aggregate(turns) if valid else {}
        follow = aggregate(turns[1:]) if args.live and valid else {}
        if valid and "hit_pct" not in totals:
            status = "incomplete cache reporting"
        row = dict(provider=name, model=model, turns=len(turns), status=status, totals=totals, follow_up=follow)
        if args.live:
            row["meters"] = turns
        results.append(row)
        if not args.json:
            counts = " ".join(f"{totals[k]:8,}" if k in totals else f"{'—':>8}" for k in ("input","cached","uncached"))
            def pct(group):
                return f"{group['hit_pct']:.2f}%" if "hit_pct" in group else "—"
            print(f"{name:16} {model or '—':24} {len(turns):5} {counts} {pct(totals):>7} {pct(follow):>10}",
                  status if status != "ok" else "", flush=True)
            if args.live and turns:
                print("  Cached/input by turn:", "  ".join(
                    f"{t['cached_input_tokens'] if t['cache_reported'] else '—'}/{t['input_tokens']}" for t in turns))
    if args.json:
        print(json.dumps(results, indent=2))
    raise SystemExit(int(failed))


if __name__ == "__main__":
    main()
