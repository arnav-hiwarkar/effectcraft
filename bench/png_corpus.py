"""Count distinct scenes per route without pooling cold, iterative or device regimes."""

import argparse
from collections import defaultdict
import json
from pathlib import Path


def summarize(rows):
    groups = defaultdict(list)
    for row in rows:
        info = row["export"]
        groups[(row["regime"], info["gpu_attached"], info["disk_configured"], info["disk_active"],
                info.get("bits", 8), info.get("channels"))].append(row)
    for (regime, gpu, disk, active, bits, channels), samples in groups.items():
        observed = defaultdict(set)
        scenes = set()
        traced = set()
        for row in samples:
            scene = row["scene"]
            scenes.add(scene)
            for route in ("held", "disk", "recent", "carry", "cycle", "rgba", "matte", "partial",
                          "no_draw_shared", "repeat_draw_requests", "repeat_representatives",
                          "repeat_keyed_representatives", "repeat_unkeyed_representatives",
                          "repeat_unclassified_representatives"):
                if row["counts"].get(route, 0):
                    observed[route].add(scene)
            if row["layers"] is not None:
                traced.add(scene)
                for decision, count in row["layers"].items():
                    if count and "." in decision and not decision.endswith("_layers"):
                        observed[decision].add(scene)
        yield dict(format=f"PNG{bits}", channels=channels, regime=regime, gpu_attached=gpu, disk_configured=disk, disk_active=active,
                   scenes=sorted(scenes), with_layer_records=sorted(traced),
                   observed_scenes={key: sorted(value) for key, value in sorted(observed.items())},
                   below_two_observed=sorted(k for k, v in observed.items() if len(v) < 2),
                   trials=[dict(scene=row["scene"], png_encode=row.get("png_encode"), stages=row.get("stages"),
                                candidate_batch_share=row["candidate_batch_share"],
                                unlimited_history_batch_share=row["unlimited_history_batch_share"],
                                verdict=row["verdict"]) for row in samples])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("reports", nargs="+", type=Path)
    args = parser.parse_args()
    print(json.dumps(list(summarize(json.loads(p.read_text()) for p in args.reports)), indent=2))
