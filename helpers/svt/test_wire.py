"""The low-delay SDK may accept a request and silently replace its tune."""
import unittest

from check_wire import settings


class Settings(unittest.TestCase):
    def test_trial_and_live_must_keep_vq(self):
        trial = b"preset / tune / pred struct : 8 / VQ / low delay\n"
        settings(trial * 2, 8, True)
        psnr = trial.replace(b"VQ", b"PSNR")
        settings(psnr * 2, 8, False)
        for log in (trial, trial + psnr, psnr + trial, trial + trial.replace(b"8", b"10"),
                    b"Error parsing option enable-variance-boost: 1.\n" + trial * 2,
                    b"variance boost disabled\n" + trial * 2):
            with self.subTest(log=log), self.assertRaises(ValueError):
                settings(log, 8, True)
