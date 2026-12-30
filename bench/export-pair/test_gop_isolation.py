"""Adversarial H75 receipts and gate checks."""

import json
import unittest
from unittest.mock import patch

import gop_isolation as gop


def trace():
    return "\n".join([
        "Software Rendering", "built-in software encoder",
        "GOP RAM trial: 2 lanes fit 24 groups at 640x360",
        "gop_open lanes=2 shards=false fresh=true",
        *(["decoder_workers=1"] * 3),
        *(["lane_batch=2"] * 48),
        *(f"cursor={i // 4 % 2} track=0 packet={i} pts={i * 1024} target_pts={i * 1024}"
          for i in range(96)),
        "decoded=96 frames=96", "frames 96 bytes 123 wall 3",
        "export took 3 s for 96 frames busy rendering frames 2 s, encoder 1 s",
    ])


def experiment():
    return [{arm: dict(sha256="same", workers=1 if arm == "shallow" else 4,
                       wall=13 if arm == "off" else 10, rss=20, feeds=115,
                       render=6, encode=5, busy_minus_wall=0)
             for arm in gop.ARMS} for _ in range(7)]


class Isolation(unittest.TestCase):
    def test_requires_both_cursors_and_actual_intervention(self):
        log = trace()
        gop.inspect_log(log, "shallow", 4, True)
        for old, new in [
            ("cursor=1", "cursor=0"), ("packet=95 ", "packet=94 "),
            ("decoder_workers=1", "decoder_workers=4"), ("lane_batch=2", "lane_batch=1"),
            ("fresh=true", "fresh=false"), ("Software Rendering", "Software Rendering fallback"),
            ("24 groups", "2 groups"),
            ("decoded=96", "decoded=97"),
            ("Software Rendering", "Software Rendering. Taken from an earlier export: 1 frames"),
            ("built-in software encoder", "built-in software encoder (hardware encoding was not used: error)"),
            ("cursor=1 track=0 packet=4 ", "cursor=0 track=0 packet=4 "),
        ]:
            with self.subTest(old=old), self.assertRaises(ValueError):
                gop.inspect_log(log.replace(old, new), "shallow", 4, True)
        with self.assertRaises(ValueError):
            gop.inspect_log(log, "shallow", 4, False)

    def test_serial_must_really_disable_overlap(self):
        log = trace().replace("lanes=2", "lanes=1").replace("workers=1", "workers=4")
        log = "\n".join(line for line in log.splitlines() if not line.startswith(("GOP", "lane_batch", "cursor")))
        log = log.replace("decoder_workers=4\n", "", 1)
        gop.inspect_log(log + "\nschedule=serial" * 48, "serial", 4, False)
        for schedule in ("\nschedule=beside" * 48, "\nschedule=serial" * 47):
            with self.assertRaisesRegex(ValueError, "overlap"):
                gop.inspect_log(log + schedule, "serial", 4, False)

    def test_count_resubmissions_without_concealing_a_missing_packet(self):
        log = trace().replace("decoded=96", "decoded=97")
        log += "\ncursor=0 track=0 packet=1 pts=1024 target_pts=0"
        row = gop.inspect_log(log, "shallow", 4, True)
        self.assertEqual((row["feeds"], row["same_cursor_repeats"]), (97, 1))
        with self.assertRaisesRegex(ValueError, "missing cursor or packet"):
            gop.inspect_log(log.replace("packet=0 ", "packet=1 "), "shallow", 4, True)

    def test_trace_excluded_from_timing_but_included_in_parity_and_feed_limit(self):
        blocks = experiment()
        blocks[0]["shallow"].update(wall=100, rss=200)
        blocks[1]["shallow"]["wall"] = 20
        blocks[2]["shallow"]["wall"] = 20
        self.assertEqual(gop.summarize(blocks, 4)["shallow_rejections"], [])
        blocks[0]["shallow"]["feeds"] += 1
        self.assertEqual(gop.summarize(blocks, 4)["shallow_rejections"], ["feeds"])
        blocks[0]["serial"]["sha256"] = "different"
        with self.assertRaises(ValueError):
            gop.summarize(blocks, 4)

    def test_wrong_pts_keyframe_or_extra_stream_invalidates_a_byte_match(self):
        stream = dict(codec_name="vp9", width=640, height=360, time_base="1/1000")
        frames = [dict(pts=i * 100, key_frame=int(i % 4 == 0)) for i in range(96)]
        with patch.object(gop.subprocess, "check_output") as probe:
            probe.return_value = json.dumps(dict(streams=[stream], frames=frames))
            gop.check_video("trial", 4)
            for streams, last in [([stream, stream], frames[-1]), ([stream], dict(pts=9400, key_frame=0)),
                                  ([stream], dict(pts=9500, key_frame=1))]:
                probe.return_value = json.dumps(dict(streams=streams, frames=frames[:-1] + [last]))
                with self.subTest(last=last), self.assertRaises(ValueError):
                    gop.check_video("trial", 4)

    def test_control_must_pass_wall_memory_and_gain(self):
        blocks = experiment()
        for block in blocks:
            block["shallow"].update(wall=14, rss=21)
        self.assertCountEqual(gop.summarize(blocks, 48)["shallow_rejections"], ["wall", "rss", "speedup"])
        with self.assertRaises(ValueError):
            gop.summarize(blocks[:-1], 48)
        blocks[1]["parallel"]["workers"] = 2
        with self.assertRaises(ValueError):
            gop.summarize(blocks, 48)
