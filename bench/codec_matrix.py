"""Measure one named contrast between two applications and two encoder builds."""
import argparse
import os
from pathlib import Path

from build_patched_cli import STACK, sha, verify_link
from corpus_report import read, require

# The standard gate already runs the fourth side of the square, stock vs stock.
PAIRS = {
    "base-codec": ("base", "base-stack"),
    "head-codec": ("head", "head-stack"),
    "application": ("base-stack", "head-stack"),
    "combined": ("base", "head-stack"),
}


def inputs(dist, revisions, attempt):
    from ci_gate import verify_codec

    arms = {}
    patches = [{"name": p.name, "sha256": d} for p, d in STACK]
    sources = set()
    for side, rev in revisions.items():
        stock = dist / side
        require(stock.with_suffix(".rev").read_text().strip() == rev, "wrong stock revision")
        require(stock.with_suffix(".run").read_text().strip() == attempt, "mixed build attempts")
        stock_sha = sha(stock)
        require(stock.with_suffix(".sha256").read_text().split()[0] == stock_sha, "stock digest changed")
        verify_link(stock)
        arms[side] = dict(revision=rev, sha256=stock_sha)
        staged = dist / (side + "-stack")
        receipt = read(staged / "receipt.json")
        digest = sha(staged / "effectcraft-cli")
        verify_codec(receipt, rev, stock_sha, digest)
        require(receipt.get("patches") == patches, "missing, reordered or substituted patch")
        require(receipt.get("attempt") == attempt, "mixed codec build attempts")
        targets = receipt.get("staged_targets", {}).get("crates/video/Cargo.toml", [])
        require(any(t["target"] == "craft_video" and "hevc-encode" in t["features"] for t in targets),
                "staged codec did not compile the HEVC encoder")
        source = receipt.get("video_source_sha256")
        require(source, "missing linked encoder source digest")
        verify_link(staged / "effectcraft-cli", source)
        sources.add(source)
        arms[staged.name] = dict(revision=rev, sha256=digest, receipt=receipt)
    require(len(sources) == 1, "different staged encoder sources")
    require(len({arm["sha256"] for arm in arms.values()}) == 4, "four distinct binaries required")
    return arms


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("pair", choices=PAIRS)
    pair = parser.parse_args().pair
    # The pinned generator binds its paths on import. Each contrast gets a
    # private directory, even when a previous contrast held or failed.
    root = Path("matrix").resolve() / pair
    root.mkdir(parents=True)
    os.environ["BENCH"] = str(root)
    import ci_gate as gate

    run = f"{os.environ['GITHUB_RUN_ID']}.{os.environ['GITHUB_RUN_ATTEMPT']}"
    revisions = {"base": os.environ["BASE_SHA"], "head": os.environ["GITHUB_SHA"]}
    dist = Path("dist").resolve()
    arms = inputs(dist, revisions, run)
    left, right = PAIRS[pair]
    for path, arm in ((gate.census.BASE, left), (gate.census.HEAD, right)):
        target = dist / arm
        if arm.endswith("-stack"):
            target /= "effectcraft-cli"
        path.symlink_to(target)
        gate.census.invoke(path, "--help")
    gate.census.REPORT = Path("report") / pair
    gate.census.REPORT.mkdir()
    gate.census.save("manifest", dict(run=run, base=arms[left], head=arms[right], arms=arms,
                                      gate=Path("bench/gate.rev").read_text().strip(),
                                      generator=os.environ["GENERATOR"], census=os.environ["CENSUS"]))
    gate.expression_scenes.install(gate.census)
    return gate.run(comparison_label=f"{left} vs {right}")


if __name__ == "__main__":
    raise SystemExit(main())
