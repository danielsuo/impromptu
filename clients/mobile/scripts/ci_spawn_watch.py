"""Temporary CI diagnostic: log bursts of process creation and sample the test app during one."""
import collections, os, subprocess, sys, time

out = sys.argv[1]
known, names, t0, samples = set(), {}, time.time(), 0
prev_self, window, start = None, collections.Counter(), time.time()
while time.time() - t0 < 1500:
    rows = subprocess.run(["ps", "-axo", "pid=,ppid=,pcpu=,comm="], capture_output=True, text=True).stdout.splitlines()
    parsed = []
    for row in rows:
        f = row.split(None, 3)
        if len(f) == 4:
            parsed.append((int(f[0]), int(f[1]), float(f[2]), f[3]))
    names.update({p: c for p, _, _, c in parsed})
    for pid, ppid, _, comm in parsed:
        if pid not in known:
            known.add(pid)
            window[f"{names.get(ppid, ppid)} -> {comm}"] += 1
    if time.time() - start >= 5:
        # A fresh child's pid shows how many processes started, including ones too short to see.
        child = subprocess.Popen(["/usr/bin/true"]); child.wait()
        spawned = child.pid - prev_self if prev_self else 0
        prev_self = child.pid
        load = os.getloadavg()[0]
        stamp = time.strftime("%H:%M:%S", time.gmtime())
        print(f"{stamp} spawned={spawned} load={load:.1f} procs={len(parsed)}", flush=True)
        if spawned > 100 or load > 20:
            for k, n in window.most_common(12):
                print(f"    new x{n}: {k[-220:]}", flush=True)
            for p in sorted(parsed, key=lambda r: -r[2])[:8]:
                print(f"    cpu {p[2]}%: {p[0]} {p[3][-140:]}", flush=True)
            app = [p[0] for p in parsed if p[3].endswith("/Impromptu.app/Impromptu")]
            if spawned > 100 and app and samples < 4:
                samples += 1
                subprocess.Popen(["sample", str(app[0]), "2", "-file", f"{out}/app-sample-{samples}.txt"],
                                 stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        window.clear(); start = time.time()
    time.sleep(0.5)
