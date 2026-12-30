"""Is this machine quiet enough to time models on? Mac only.

    machine.py [--anyway]

Prints what is using memory and processor, saves it to OUT/machine.json, and stops if something
would distort the timings. --anyway goes on and leaves the reasons in the file.
"""
import json
import os
import platform
import re
import subprocess
import sys
import time

from common import OUT, write_json

MAX_SWAP_GB, MAX_APP_GB, MAX_LOAD = 1.0, 1.5, 3.0


def output(*command):
    return subprocess.run(command, capture_output=True, text=True).stdout


def apps(text):
    """GB per app from `ps -axo rss=,comm=`, largest first."""
    found = {}
    for line in text.splitlines():
        rss, _, path = line.strip().partition(" ")
        inside = re.search(r"/([^/]+)\.app/", path)
        name = inside.group(1) if inside else path.strip().rsplit("/", 1)[-1]
        found[name] = found.get(name, 0) + int(rss) / 1048576
    return dict(sorted(found.items(), key=lambda x: -x[1]))


def problems(state):
    out = []
    if state["swap_gb"] > MAX_SWAP_GB:
        out.append(f"{state['swap_gb']:.1f} GB of memory is swapped to disk. Restart the Mac to clear it")
    if state["load"] > MAX_LOAD:
        out.append(f"the processor is busy (load {state['load']:.1f}). Wait a few minutes")
    if not state["on_power"]:
        out.append("the Mac runs on battery. Plug it in")
    if state["low_power_mode"]:
        out.append("low power mode is on. Turn it off")
    for name, gb in state["apps_gb"].items():
        if "Virtualization" in name:
            out.append(f"a virtual machine uses {gb:.1f} GB. Stop it, for example with: podman machine stop")
        elif gb > MAX_APP_GB:
            out.append(f"{name} uses {gb:.1f} GB. Quit it")
    return out


def look():
    swap = re.search(r"used = ([\d.]+)M", output("sysctl", "vm.swapusage"))
    return {
        "at": time.strftime("%Y-%m-%d %H:%M:%S"), "machine": platform.platform(),
        "swap_gb": float(swap.group(1)) / 1024 if swap else 0.0,
        "load": os.getloadavg()[0],
        "on_power": "AC Power" in output("pmset", "-g", "batt"),
        "low_power_mode": bool(re.search(r"(lowpowermode|powermode)\s+1", output("pmset", "-g"))),
        "apps_gb": {k: round(v, 2) for k, v in list(apps(output("ps", "-axo", "rss=,comm=")).items())[:12]},
    }


if __name__ == "__main__":
    if platform.system() != "Darwin":
        raise SystemExit(0)
    state = look()
    state["problems"] = problems(state)
    write_json(OUT / "machine.json", state)
    print(json.dumps(state, indent=2))
    if state["problems"] and "--anyway" not in sys.argv:
        raise SystemExit("not quiet enough:\n  " + "\n  ".join(state["problems"]))
