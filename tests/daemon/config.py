#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
# usage: python3 tests/daemon/config.py   (unit checks over what snarkd takes as a VM it can start)
# Imports the daemon and calls its helpers directly: no server listens, no VM starts, nothing is
# replaced.
import os
import re
import shutil
import sys
import tempfile
import unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
sys.path.insert(0, os.path.join(ROOT, "service"))
import snarkd

VID = "vm-000000000a"


def manager(jailer):
    """A daemon with its own empty state dir and the real configuration, except for the jailer
    switch; returns the daemon and the directory to delete afterwards."""
    wd = tempfile.mkdtemp()
    at = os.path.join(wd, "conf")
    with open(os.path.join(ROOT, "config", "snark.conf")) as f:
        conf = f.read()
    conf = re.sub(r"^USE_JAILER=.*", f"USE_JAILER={1 if jailer else 0}", conf, flags=re.M)
    conf = re.sub(r"^STATE_DIR=.*", f"STATE_DIR={wd}/state", conf, flags=re.M)
    with open(at, "w") as f:
        f.write(conf)
    cfg = snarkd.Config(at)
    os.makedirs(cfg.vms_dir, exist_ok=True)
    return snarkd.Manager(cfg), wd


class AStoppableVm(unittest.TestCase):
    def setUp(self):
        self.wd = []
        self.jailed, wd = manager(1)
        self.plain, wd2 = manager(0)
        self.wd = [wd, wd2]
        for mgr in (self.jailed, self.plain):
            mgr.vms[VID] = dict(id=VID, name=None, status="stopped", desired="stopped")

    def tearDown(self):
        for mgr in (self.jailed, self.plain):
            mgr.pool.shutdown(wait=False)
        for wd in self.wd:
            shutil.rmtree(wd, ignore_errors=True)

    def test_the_config_a_jailed_vm_can_be_started_with_is_the_jails(self):
        d = os.path.join(self.jailed.cfg.state_dir, "jail/firecracker", VID, "root")
        os.makedirs(d, exist_ok=True)
        open(os.path.join(d, "vm.json"), "w").close()
        self.assertTrue(self.jailed.has_config(VID))

    def test_a_vm_whose_firecracker_never_ran_can_still_be_started(self):
        d = os.path.join(self.plain.cfg.vms_dir, VID)
        os.makedirs(d, exist_ok=True)
        open(os.path.join(d, "vm.json"), "w").close()
        self.assertTrue(self.plain.has_config(VID))

    def test_a_vm_with_nothing_to_boot_is_refused(self):
        with self.assertRaises(snarkd.ApiError) as e:
            self.jailed.start(VID)
        self.assertEqual(e.exception.status, 409)


if __name__ == "__main__":
    unittest.main(verbosity=2)
