#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
# usage: python3 tests/daemon/lifecycle.py   (unit checks over the states snarkd records for a VM)
# Imports the daemon and calls its helpers directly: no server listens, nothing is replaced. A
# "firecracker" here is a real process snarkd recognises by its /proc entry, killed like any guest
# that powers itself off.
import os
import re
import shutil
import subprocess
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


def firecracker(wd):
    """A live process whose /proc/<pid>/cmdline names itself firecracker, as one VM's would."""
    exe = os.path.join(wd, "firecracker")
    shutil.copy(shutil.which("sleep"), exe)
    p = subprocess.Popen([exe, "600"])
    return p


class Snarkd(unittest.TestCase):
    def setUp(self):
        self.wd = []
        self.mgr = []

    def tearDown(self):
        for mgr in self.mgr:
            mgr.pool.shutdown(wait=False)
        for wd in self.wd:
            shutil.rmtree(wd, ignore_errors=True)

    def daemon(self, jailer, status="stopped", **vm):
        mgr, wd = manager(jailer)
        self.wd.append(wd)
        self.mgr.append(mgr)
        mgr.vms[VID] = dict(id=VID, name=None, status=status, desired="stopped", **vm)
        return mgr


class Startable(Snarkd):
    def test_the_config_a_jailed_vm_can_be_started_with_is_the_jails(self):
        mgr = self.daemon(1)
        d = os.path.join(mgr.cfg.state_dir, "jail/firecracker", VID, "root")
        os.makedirs(d, exist_ok=True)
        open(os.path.join(d, "vm.json"), "w").close()
        self.assertTrue(mgr.has_config(VID))

    def test_a_vm_whose_firecracker_never_ran_can_still_be_started(self):
        mgr = self.daemon(0)
        d = os.path.join(mgr.cfg.vms_dir, VID)
        os.makedirs(d, exist_ok=True)
        open(os.path.join(d, "vm.json"), "w").close()
        self.assertTrue(mgr.has_config(VID))

    def test_a_vm_with_nothing_to_boot_is_refused(self):
        mgr = self.daemon(1)
        with self.assertRaises(snarkd.ApiError) as e:
            mgr.start(VID)
        self.assertEqual(e.exception.status, 409)
        self.assertNotIn("stopped", e.exception.message)  # the vm is stopped: its state is not the problem

    def test_a_stopped_vm_can_be_started_again(self):
        mgr = self.daemon(1, status="running")
        d = os.path.join(mgr.cfg.state_dir, "jail/firecracker", VID, "root")
        os.makedirs(d, exist_ok=True)
        open(os.path.join(d, "vm.json"), "w").close()
        mgr.submit = lambda fn, *a: fn(*a)  # run jobs inline
        mgr.run_script = lambda vm, script: None
        mgr.stop(VID)  # runs inline: the vm is stopped
        mgr.start(VID)
        self.assertEqual(mgr.vms[VID]["status"], "running")  # jobs run inline: stop then start, end to end


class AfterAFailedStart(Snarkd):
    """Out of memory or disk space during a start: the VM is left failed, and snarkd must still
    be able to bring it down again."""

    def test_a_vm_that_failed_to_start_can_still_be_stopped(self):
        mgr = self.daemon(1, status="failed", error="vm-start.sh exit 1: ERROR: failed to start")
        ops = []
        mgr.submit = lambda fn, *a: fn(*a)
        mgr._run_op = lambda vm, script, final: ops.append(script)
        mgr.stop(VID)
        self.assertEqual(ops, ["vm-stop.sh"])
        self.assertEqual(mgr.vms[VID]["status"], "stopping")

    def test_a_vm_that_failed_to_start_leaves_nothing_running_behind_it(self):
        mgr = self.daemon(1, status="starting")
        killed = []
        mgr.kill_fc = lambda vid: killed.append(vid)

        def no_memory(vm, script):
            raise RuntimeError("vm-start.sh exit 1: ERROR: could not allocate guest memory")

        mgr.run_script = no_memory
        mgr._run_op(mgr.vms[VID], "vm-start.sh", "running")
        self.assertEqual(killed, [VID])
        self.assertEqual(mgr.vms[VID]["status"], "failed")


class Reconciled(Snarkd):
    def setUp(self):
        super().setUp()
        self.fc = []

    def tearDown(self):
        for p in self.fc:
            p.kill()
            p.wait()
        super().tearDown()

    def pid_file(self, mgr, pid):
        d = os.path.join(mgr.cfg.vms_dir, VID)
        os.makedirs(d, exist_ok=True)
        with open(os.path.join(d, "firecracker.pid"), "w") as f:
            f.write(f"{pid}\n")

    def test_a_vm_started_outside_snark_is_reported_running(self):
        mgr = self.daemon(0, status="failed", error="vm-start.sh exit 1: boot timed out")
        p = firecracker(mgr.cfg.state_dir)
        self.fc.append(p)
        self.pid_file(mgr, p.pid)
        mgr.reconcile()
        self.assertEqual((mgr.vms[VID]["status"], mgr.vms[VID]["desired"]), ("running", "running"))
        self.assertIsNone(mgr.vms[VID]["error"])
        self.assertIsNotNone(mgr.vms[VID]["ready_at"])

    def test_a_vm_stopped_outside_snark_is_reported_stopped(self):
        mgr = self.daemon(0, status="running", ready_at=0)
        p = firecracker(mgr.cfg.state_dir)
        self.fc.append(p)
        self.pid_file(mgr, p.pid)
        p.kill()
        p.wait()
        mgr.reconcile()
        self.assertEqual((mgr.vms[VID]["status"], mgr.vms[VID]["desired"]), ("stopped", "stopped"))

    def test_a_vm_snark_knows_nothing_about_still_waits_for_its_first_boot(self):
        mgr = self.daemon(0, status="queued")
        p = firecracker(mgr.cfg.state_dir)
        self.fc.append(p)
        self.pid_file(mgr, p.pid)
        mgr.reconcile()
        self.assertEqual(mgr.vms[VID]["status"], "queued")


if __name__ == "__main__":
    unittest.main(verbosity=2)
