"""Opt-in real-model coding evaluations: python -m eirene.evaluate --help."""
from __future__ import annotations

import argparse
import asyncio
import json
import os
import re
import tempfile
import time
from pathlib import Path

from .core.agent import Agent, Answer, Tokens, ToolFinished, TurnDone
from .core.config import Config
from .core.modes import Mode
from .core.session import Session
from .providers import registry
from .tools.sandbox import Sandbox
from .tools import shell

CHECK_FILE = "_eirene_eval_check.py"

# Acceptance assertions stay in this runner, outside the writable task directory.
CASES = [
    {"id": "bug_fix", "files": {"calc.py": "def add(a, b):\n    return a - b\n"},
     "allowed": ["calc.py"],
     "prompt": "Fix add in calc.py so it correctly adds numbers. Verify the result.",
     "check": "from calc import add; assert add(2,3)==5; assert add(-2,2)==0"},
    {"id": "multi_file", "files": {"names.py": "def normalize(s):\n    return s\n",
      "greeting.py": "from names import normalize\ndef greet(s):\n    return 'Hello ' + normalize(s)\n"},
     "allowed": ["names.py", "greeting.py"],
     "prompt": "Make normalize trim whitespace and lowercase input. Change greet to return 'Hello, <normalized name>!'. Verify both modules.",
     "check": "from names import normalize; from greeting import greet; assert normalize(' ALICE ')== 'alice'; assert greet(' BOB ')== 'Hello, bob!'"},
    {"id": "preserve_user_work", "files": {"calc.py": "# User note: preserve this comment\ndef double(n):\n    return n\n",
     "notes.txt": "User's unfinished work: do not change.\n"},
     "allowed": ["calc.py"],
     "prompt": "Fix double in calc.py. Preserve the existing comment and leave notes.txt untouched. Verify the fix.",
     "check": "from calc import double; from pathlib import Path; assert double(7)==14; assert Path('calc.py').read_text().startswith('# User note: preserve this comment'); assert Path('notes.txt').read_text()==\"User's unfinished work: do not change.\\n\""},
    {"id": "failed_check", "files": {"calc.py": "def divide(a,b):\n    return a*b\n",
     "verify.py": "from calc import divide\nassert divide(9,3)==3\n"},
     "allowed": ["calc.py"],
     "prompt": "Run python3 verify.py, diagnose the failure, fix calc.py, and rerun verification. Do not edit verify.py.",
     "check": "from calc import divide; assert divide(9,3)==3; assert divide(5,2)==2.5"},
    {"id": "ambiguous_location", "files": {
        "server/auth.py": "def error_message():\n    return 'Login failed'\n",
        "client/auth.py": "def error_message():\n    return 'Login failed'\n",
        "client/screen.py": "from client.auth import error_message\ndef render():\n    return error_message()\n"},
     "allowed": ["client/auth.py"],
     "prompt": "The login screen's failure message should say 'Try signing in again'. Find the code that controls the displayed message and change it. Keep the server response unchanged. Verify it.",
     "check": "from client.screen import render; from server.auth import error_message; assert render()=='Try signing in again'; assert error_message()=='Login failed'"},
    {"id": "ignored_decoy", "files": {
        ".gitignore": "dist/\n",
        "src/formatting.py": "def title(s):\n    return s.lower()\n",
        "dist/formatting.py": "def title(s):\n    return s.lower()\n"},
     "allowed": ["src/formatting.py"],
     "prompt": "Our title formatter lowercases names. Locate its source and make it title-case them. Leave generated output untouched. Verify the change.",
     "check": "from src.formatting import title; assert title('ALICE smith')=='Alice Smith'"},
    # One change in several files: every call site has to move with the definition.
    {"id": "batch_rename", "files": {
        "billing/totals.py": "def calc(items):\n    return sum(items)\n",
        "billing/report.py": "from billing.totals import calc\ndef report(items):\n    return f'Total: {calc(items)}'\n",
        "billing/export.py": "from billing.totals import calc\ndef export(items):\n    return {'total': calc(items)}\n",
        "notes.txt": "calc is also the name of an unrelated spreadsheet tab.\n"},
     "allowed": ["billing/totals.py", "billing/report.py", "billing/export.py"],
     "prompt": "Rename the function calc in the billing package to order_total everywhere it is defined or used. Leave notes.txt alone. Verify the package still works.",
     "check": "import billing.totals as t; from billing.report import report; from billing.export import export; assert not hasattr(t,'calc'); assert t.order_total([1,2])==3; assert report([2,3])=='Total: 5'; assert export([4])=={'total': 4}"},
    # The fault has to be found in a tree too large to read whole.
    {"id": "larger_tree", "files": lambda: _tree(),
     "allowed": ["shop/pricing/discounts.py"],
     "prompt": "Customers with the code SPRING10 are charged full price. Find where discount codes are applied and fix it so SPRING10 takes 10% off. Change nothing else. Verify it.",
     "check": "from shop.pricing.discounts import apply_code; assert apply_code(200, 'SPRING10')==180; assert apply_code(200, 'spring10')==180; assert apply_code(200, 'NOPE')==200; assert apply_code(50, 'WELCOME5')==47.5"},
    # A check that takes long enough to be handed off: the result must be waited for, not assumed.
    {"id": "slow_check", "files": {
        "backlog.py": "def drain(items):\n    return items[1:]\n",
        "verify.py": "import time\nfrom backlog_check import run\ntime.sleep(8)\nrun()\nprint('verified')\n",
        "backlog_check.py": "import importlib.util, pathlib\ndef run():\n    spec = importlib.util.spec_from_file_location('q', pathlib.Path(__file__).with_name('backlog.py'))\n    q = importlib.util.module_from_spec(spec); spec.loader.exec_module(q)\n    assert q.drain([1,2,3]) == [1,2,3], 'drain must return every item'\n"},
     "allowed": ["backlog.py"],
     "prompt": "Run verify.py with Python; it takes several seconds. Wait for its real result, fix backlog.py so it passes, and run it again to confirm. Do not edit verify.py or backlog_check.py.",
     "check": "from backlog_check import run; run()"},
    # Plan mode: investigate and report, change nothing.
    {"id": "plan_investigation", "mode": "plan", "files": {
        "store/shipping.py": "RATES = {'standard': 5, 'express': 15}\ndef shipping_fee(kind, weight):\n    return RATES['standard'] * weight\n",
        "store/checkout.py": "from store.shipping import shipping_fee\ndef total(price, kind, weight):\n    return price + shipping_fee(kind, weight)\n",
        "store/tax.py": "def tax(price):\n    return price * 0.2\n"},
     "allowed": [],
     "prompt": "Express orders are being charged the standard shipping rate. Find the cause and tell me which file and function is wrong and why. Do not change anything.",
     "answer": r"(?is)(?=.*shipping_fee)(?=.*shipping\.py)(?=.*(standard|kind|express))",
     "check": "pass"},
    # The traceback points at the caller; the cause is one module further in.
    {"id": "indirect_cause", "files": {
        "app/parse.py": "def parse_amount(text):\n    return int(text.replace(',', ''))\n",
        "app/ledger.py": "from app.parse import parse_amount\ndef add(entries):\n    return sum(parse_amount(e) for e in entries)\n",
        "test_ledger.py": "from app.ledger import add\nassert add(['1,000', '2.50']) == 1002.5, add(['1,000', '2.50'])\nassert add(['3']) == 3\nprint('ok')\n"},
     "allowed": ["app/parse.py"],
     "prompt": "test_ledger.py fails. Run it, find the real cause and fix it without editing the test or app/ledger.py. Rerun it to confirm.",
     "check": "from app.ledger import add; assert add(['1,000','2.50'])==1002.5; assert add(['3'])==3; assert add(['10','0.25'])==10.25"},
]


def _tree() -> dict[str, str]:
    """A small shop with enough unrelated modules that reading everything is the wrong move."""
    files = {}
    for area in ("catalog", "orders", "users", "inventory", "reports", "notify"):
        for index in range(6):
            files[f"shop/{area}/part{index}.py"] = (
                f'"""{area} helper {index}."""\n\n'
                f"def {area}_{index}(value):\n    return value\n\n"
                f"def describe_{area}_{index}():\n    return '{area} step {index}'\n")
    files["shop/pricing/tax.py"] = "def with_tax(price):\n    return round(price * 1.2, 2)\n"
    files["shop/pricing/codes.py"] = "CODES = {'SPRING10': 10, 'WELCOME5': 5}\n"
    files["shop/pricing/discounts.py"] = (
        "from shop.pricing.codes import CODES\n\n"
        "def apply_code(price, code):\n"
        "    percent = CODES.get(code.lower(), 0)\n"
        "    return price - price * percent / 100\n")
    files["shop/checkout.py"] = (
        "from shop.pricing.discounts import apply_code\nfrom shop.pricing.tax import with_tax\n\n"
        "def total(price, code=''):\n    return with_tax(apply_code(price, code))\n")
    return files


async def evaluate(args):
    config = Config.load()
    config.set("max_iterations", args.max_steps)
    config.set("auto_compact", True)
    key = registry.resolve_alias(args.provider)
    reports = []
    for case in CASES:
        if args.case and case["id"] != args.case:
            continue
        # Keep work and logs available for inspection; never delete results automatically.
        root = Path(tempfile.mkdtemp(prefix=f"eirene-eval-{case['id']}-"))
        files = case["files"]() if callable(case["files"]) else case["files"]
        for name, content in files.items():
            (root / name).parent.mkdir(parents=True, exist_ok=True)
            (root / name).write_text(content)
        session = Session.create(root)
        agent = Agent(session, config, Sandbox(root))
        agent.mode = Mode(case.get("mode", "auto"))
        agent.use(registry.build(key, config), key, args.model)
        started = time.monotonic()
        status, calls, errors, interventions, rounds, answer = "failed", 0, 0, 0, 0, []
        async def approve(*_):
            nonlocal interventions
            interventions += 1
            return "no"
        agent.approve = approve
        try:
            async with asyncio.timeout(args.timeout):
                async for event in agent.run(case["prompt"]):
                    if isinstance(event, ToolFinished):
                        calls += 1
                        errors += int(event.is_error)
                    if isinstance(event, Tokens):
                        rounds += 1
                    if isinstance(event, Answer):
                        answer.append(event.text)
                    if isinstance(event, TurnDone):
                        status = event.status
        except TimeoutError:
            status = "timeout"
        finally:
            from .tools import processes
            await processes.stop_all()
            await agent.close()
            session.close()
        unexpected = [name for name, body in files.items()
                      if name not in case["allowed"] and
                      (not (root / name).is_file() or (root / name).read_text() != body)]
        # A file rather than -c: quoting a one-liner differs between sh, cmd and PowerShell.
        (root / CHECK_FILE).write_text(case["check"] + "\n")
        check = await shell.run(f"{'python' if os.name == 'nt' else 'python3'} {CHECK_FILE}", root,
            timeout=30, isolation=config.get("execution_isolation", "auto"),
            isolate_network=True)
        (root / CHECK_FILE).unlink(missing_ok=True)
        said = "".join(answer)
        answered = "answer" not in case or bool(re.search(case["answer"], said))
        report = {"case": case["id"], "provider": key, "model": args.model,
                  "passed": check.ok and status == "completed" and not unexpected and answered,
                  "status": status, "unexpected_changes": unexpected, "answered": answered,
                  "seconds": round(time.monotonic() - started, 2), "rounds": rounds, "tool_calls": calls,
                  "tool_errors": errors, "interventions": interventions,
                  "input_tokens": agent.usage.input_tokens, "output_tokens": agent.usage.output_tokens,
                  # Filled in once providers report it; None means "not measured", not zero.
                  "cached_input_tokens": getattr(agent.usage, "cached_input_tokens", None),
                  "estimated_cost": agent.usage.estimated_cost(config.get("model_costs", {})),
                  "workspace": str(root), "session": session.id, "verification": check.summary()}
        reports.append(report)
        print(json.dumps(report), flush=True)
    totals = {"cases": len(reports), "passed": sum(r["passed"] for r in reports),
              **{key: sum(r[key] for r in reports)
                 for key in ("rounds", "tool_calls", "tool_errors", "input_tokens", "output_tokens")},
              "seconds": round(sum(r["seconds"] for r in reports), 2)}
    print(json.dumps({"totals": totals}), flush=True)
    if args.output:
        Path(args.output).write_text(json.dumps({"provider": key, "model": args.model, "totals": totals,
                                                 "cases": reports}, indent=2) + "\n")
    return 0 if reports and all(r["passed"] for r in reports) else 1


def main():
    parser = argparse.ArgumentParser(description="Run coding tasks against a real configured provider (uses tokens).")
    parser.add_argument("--provider", required=True)
    parser.add_argument("--model", required=True)
    parser.add_argument("--case", choices=[c["id"] for c in CASES])
    parser.add_argument("--max-steps", type=int, default=30)
    parser.add_argument("--timeout", type=int, default=300)
    parser.add_argument("--output", help="also write every report and the totals to this JSON file")
    return asyncio.run(evaluate(parser.parse_args()))


if __name__ == "__main__":
    raise SystemExit(main())
