"""Compare warm session listing against an extracted Python reference."""

import argparse
import json
import math
import os
from pathlib import Path
import statistics
import subprocess
import tempfile
import time

PYTHON_LIST = """
import json
from eirene.core.session import list_sessions
fields = ('id', 'name', 'sandbox', 'turns')
print(json.dumps([{key: row[key] for key in fields} for row in list_sessions(10000)]))
"""


def sample(command, env):
    started = time.perf_counter()
    result = subprocess.run(command, env=env, check=True, stdout=subprocess.PIPE)
    return time.perf_counter() - started, result.stdout


def measure(python, reference, rust, runs):
    with tempfile.TemporaryDirectory(prefix="eirene-list-bench-") as temp:
        home = Path(temp)
        sessions = home / "sessions"
        sessions.mkdir()
        record = (
            b'{"t":"meta","schema":2,"name":"Fixture","sandbox":"/fixture"}\n'
            b'{"t":"user","content":"Example prompt"}\n'
            b'{"t":"assistant","content":"Example answer"}\n'
        )
        for i in range(10_000):
            path = sessions / f"fixture-{i:05d}.jsonl"
            path.write_bytes(record)
            timestamp = 1_700_000_000 + i
            os.utime(path, (timestamp, timestamp))

        env = dict(os.environ, EIRENE_HOME=temp, PYTHONPATH=str(reference.resolve()))
        commands = {
            "Python": [python, "-P", "-c", PYTHON_LIST],
            "Rust": [str(rust.resolve()), "sessions", "--json"],
        }
        expected = json.loads(sample(commands["Python"], env)[1])
        assert len(expected) == 10_000
        assert (home / "session-index.sqlite3").is_file(), "Python index warm-up failed"
        assert json.loads(sample(commands["Rust"], env)[1]) == expected

        timings = {name: [] for name in commands}
        for run in range(runs):
            names = list(commands)
            if run % 2:
                names.reverse()
            for name in names:
                elapsed, payload = sample(commands[name], env)
                assert json.loads(payload) == expected
                timings[name].append(elapsed)

    for name, samples in timings.items():
        median = statistics.median(samples)
        p95 = sorted(samples)[math.ceil(len(samples) * 0.95) - 1]
        print(f"{name}: median {median * 1000:.1f} ms, p95 {p95 * 1000:.1f} ms")
    speedup = statistics.median(timings["Python"]) / statistics.median(timings["Rust"])
    print(f"Median speedup: {speedup:.2f}x ({runs} measured runs per implementation)")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--python", required=True)
    parser.add_argument("--reference", required=True, type=Path)
    parser.add_argument("--rust", required=True, type=Path)
    parser.add_argument("--runs", type=int, default=21)
    args = parser.parse_args()
    if args.runs < 1:
        parser.error("--runs must be positive")
    measure(args.python, args.reference, args.rust, args.runs)
