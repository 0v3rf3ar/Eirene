"""Offline checks for bench-provider-cache.py using the real CLI and a synthetic curl."""
import json
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import unittest

SCRIPT = Path(__file__).with_name("bench-provider-cache.py")
BENCH = runpy.run_path(str(SCRIPT))

BINARY = Path(os.environ.get("EIRENE_TEST_BINARY", BENCH["RELEASE"])).resolve()

CURL = r'''
import json, re, sys
from pathlib import Path
fields = dict(line.split(" = ", 1) for line in sys.stdin.read().splitlines() if " = " in line)
body = json.loads(json.loads(fields.get("data-binary", '"{}"')))
if "messages" not in body:
    print('{"data":[]}')
else:
    text = json.dumps(body["messages"])
    item = re.findall(r"reference for item (\d+)", text)[-1]
    answer = re.search("Item "+item+" has reference ([a-f0-9]+)", text)[1]
    usage = dict(prompt_tokens=2048, completion_tokens=5)
    if body["model"] == "deepseek-flash":
        usage["prompt_cache_hit_tokens"] = 0 if item == "031" else 1536
    elif body["model"] in ("glm-5.1", "qwen4-max", "MiniMax-M4"):
        previous = Path("previous.json")
        if previous.exists():
            prior = json.loads(previous.read_text())
            assert body["messages"][:len(prior["messages"])] == prior["messages"]
            assert body["tools"] == prior["tools"]
        previous.write_text(json.dumps(body))
        usage["prompt_tokens_details"] = {"cached_tokens": 0 if item == "031" else 1536}
    elif body["model"] == "kimi-test":
        usage["cached_tokens"] = 0
    print("data:",json.dumps({"choices":[{"delta":{"content":answer},"finish_reason":"stop"}],"usage":usage}))
    print("\ndata: [DONE]\n")
print("\nHTTP_STATUS=200",end="")
'''


class CacheTest(unittest.TestCase):
    def test_weighted_cache(self):
        rows = [dict(input_reported=True, cache_reported=True, input_tokens=i, cached_input_tokens=c)
                for i,c in [(100,0),(300,200)]]
        self.assertEqual(BENCH["aggregate"](rows)["hit_pct"], 50)
        rows[0]["cache_reported"] = False
        self.assertEqual(BENCH["aggregate"](rows), {"input":400})

    @unittest.skipUnless(os.name=="posix" and BINARY.exists(), "needs Unix binary")
    def test_sessions(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            curl = root/"curl"
            curl.write_text(f"#!{sys.executable}\n"+CURL)
            curl.chmod(0o700)
            models = {"minimax":"MiniMax-M4","alibaba":"qwen4-max","zai":"glm-5.1","zai-coding":"glm-5.1","deepseek":"deepseek-flash","kimi":"kimi-test","huggingface":"Amazon-FMR/Ergo"}
            config = {"provider":"deepseek","model":"deepseek-flash","providers":{
                p:dict(model=m,api_key="fixture-only",request_compression="off") for p,m in models.items()}}
            (root/"config.json").write_text(json.dumps({"connection":config}))
            env = dict(PATH=temp, HOME=temp, EIRENE_HOME=temp)
            def run(*args):
                proc = subprocess.run([sys.executable,str(SCRIPT),"--binary",str(BINARY),"--json",*args],
                                      capture_output=True,text=True,env=env,timeout=30)
                self.assertEqual(proc.returncode,0,proc.stdout+proc.stderr)
                return {r["provider"]:r for r in json.loads(proc.stdout)}
            rows = run("--live")
            self.assertEqual(rows["deepseek"]["totals"]["hit_pct"],50)
            self.assertEqual(rows["deepseek"]["follow_up"]["hit_pct"],75)
            for provider in ("minimax", "alibaba", "zai", "zai-coding"):
                self.assertEqual(rows[provider]["follow_up"]["hit_pct"],75)
            self.assertEqual(rows["kimi"]["totals"]["hit_pct"],0)
            self.assertNotIn("hit_pct",rows["huggingface"]["totals"])
            self.assertEqual(run("--provider","deepseek")["deepseek"]["totals"],rows["deepseek"]["totals"])


if __name__ == "__main__":
    unittest.main()
