"""Capture a terminal frame using the frozen Python checkout and its test provider."""

import argparse
import asyncio
import os
from pathlib import Path
import random
import re
import runpy
import sys
import tempfile


async def capture(reference: Path, output: Path) -> None:
    sys.path.insert(0, str(reference))
    with tempfile.TemporaryDirectory(prefix="eirene-visual-") as temp:
        root = Path(temp)
        os.environ["EIRENE_HOME"] = str(root / "data")
        os.environ["EIRENE_REDUCE_MOTION"] = "1"
        os.environ["EIRENE_NO_UPDATE_CHECK"] = "1"
        os.environ.pop("NO_COLOR", None)
        workspace = root / "project"
        workspace.mkdir()
        fixture = runpy.run_path(str(reference / "tests/test_tui.py"))
        from eirene.providers.base import Done, TextDelta

        random.seed(0)
        provider = fixture["Script"]([TextDelta("The fixture is ready."), Done()])
        app, pilot, context = await fixture["start"](workspace, provider)
        try:
            await fixture["type_line"](pilot, "Show the fixture status.")
            await pilot.pause()
            svg = app.export_screenshot(title="Eirene")
            svg = svg.replace(str(workspace), "/tmp/eirene-visual-fixture0/project")
            svg = re.sub(r"(session&#160;)[a-f0-9]{8}", r"\g<1>00000000", svg)
            svg = re.sub(r"terminal-\d+", "terminal-fixture", svg)
            output.write_text(svg, encoding="utf-8")
        finally:
            await context.__aexit__(None, None, None)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("reference", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    asyncio.run(capture(args.reference.resolve(), args.output.resolve()))
