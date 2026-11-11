#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
# usage: python3 tests/env/merge.py   (unit checks over what snarkd accepts and keeps)
# Imports the daemon and calls its helpers directly: no server listens, nothing is replaced.
import os
import sys
import unittest

sys.path.insert(0, os.path.abspath(os.path.join(os.path.dirname(__file__), "..", "..", "service")))
import snarkd


class Accepted(unittest.TestCase):
    def test_accepts_the_names_the_guest_reads(self):
        snarkd.env_pairs(["GITHUB_TOKEN=x", "B_2=y"])
        snarkd.env_names(["GITHUB_TOKEN", "B_2"])

    def test_rejects_a_value_without_a_name(self):
        with self.assertRaises(snarkd.ApiError):
            snarkd.env_pairs(["ghp_x1234"])

    def test_rejects_a_name_the_guest_cannot_use(self):
        with self.assertRaises(snarkd.ApiError):
            snarkd.env_pairs(["github-token=x"])
        with self.assertRaises(snarkd.ApiError):
            snarkd.env_names(["github-token"])

    def test_rejects_what_is_not_a_list(self):
        for bad in (None, "GITHUB_TOKEN=x"):
            with self.assertRaises(snarkd.ApiError):
                snarkd.env_pairs(bad)


class Merged(unittest.TestCase):
    def test_a_known_name_keeps_its_place(self):
        self.assertEqual(
            snarkd.merge_env(["A=1", "B=2"], ["A=3", "C=4"], []), ["A=3", "B=2", "C=4"])

    def test_removal_matches_names_and_not_values(self):
        # nothing compares what the VM holds: the caller named variables, never values
        self.assertEqual(snarkd.merge_env(["A=whatever", "B=2"], [], ["A"]), ["B=2"])

    def test_a_forgotten_name_goes_even_when_the_same_request_seeds_it(self):
        self.assertEqual(snarkd.merge_env(["A=1"], ["B=2"], ["A", "B"]), [])


if __name__ == "__main__":
    unittest.main()
