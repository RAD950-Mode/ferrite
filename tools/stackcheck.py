#!/usr/bin/env python3
"""The main stack's use by the tasks, estimated from a firmware ELF (ferrite#73, SAFE-8.3).

    python3 tools/stackcheck.py [target/thumbv7em-none-eabihf/release/ferrite] [-v]

Every task and handler runs on the one main stack, and the interrupt executors' tasks (Radio, DSP, input) add
their stack to whatever they preempt: the UI task's deepest draw among it. Since 0.9.6 the statics have grown by
18 KB (SSTV, ACARS) and the stack's room fell from 49 KB to 31 KB, so the interrupt tasks' share is budgeted here.

Each function's frame is read from its prologue (push, vpush, sub sp) and followed through its direct calls (bl,
b.w); calls through pointers (a `dyn Panel`, a closure) are not, so a sum is a floor for those and, for paths that
never run together, a ceiling. It prints each task's deepest path and the stack's room, and fails (exit 1) when:
  - the DSP task's path on every block of audio (no decoder or stream being changed) passes DSP_STEADY_MAX;
  - the DSP task's path while APRS's decoder is put in or taken out passes DSP_AFSK_SET_MAX.
-v prints each path's functions.
"""
import os, re, subprocess, sys

ELF = "target/thumbv7em-none-eabihf/release/ferrite"
# The DSP task's interrupt preempts the UI task at any depth (ferrite#73): its share is kept small.
DSP_STEADY_MAX = 6 * 1024
DSP_AFSK_SET_MAX = 8 * 1024
# The tasks' poll functions (mangled names contain these): reached only through task pointers, so named here.
TASKS = {
    "ui": "5tasks2ui11___task_task26___task_task_inner_function0E4poll",
    "dsp": "5tasks3dsp11___task_task26___task_task_inner_function0E4poll",
    "radio": "5tasks5radio11___task_task26___task_task_inner_function0E4poll",
    "input": "5tasks5input11___task_task26___task_task_inner_function0E4poll",
}
# Paths that run only when a decoder or the PC's audio stream is changed, or for SSTV, ACARS and DSC alone.
DSP_RARE = ["7Decoder3set", "8set_sstv", "9set_acars", "7set_dsc", "8set_afsk", "6Stream3set", "9push_sstv", "10push_acars", "8push_dsc"]

HDR = re.compile(r"^([0-9a-f]+) <(.+)>:$")


def regs(args):
    m = re.search(r"\{(.*)\}", args)
    if not m:
        return 0, False
    n = 0
    for r in m.group(1).split(","):
        r = r.strip()
        if "-" in r:
            a, b = r.split("-")
            n += int(b[1:]) - int(a[1:]) + 1
        else:
            n += 1
    return n, "d" in m.group(1)


def functions(elf):
    out = subprocess.run(["arm-none-eabi-objdump", "-d", "--no-show-raw-insn", elf], capture_output=True, text=True, check=True).stdout
    funcs, cur = {}, None
    for line in out.splitlines():
        m = HDR.match(line)
        if m:
            cur = {"name": m.group(2), "addr": int(m.group(1), 16), "frame": 0, "calls": set()}
            funcs[cur["addr"]] = cur
            continue
        parts = line.split("\t")
        if cur is None or len(parts) < 2:
            continue
        ins, args = parts[1].strip(), parts[2].strip() if len(parts) > 2 else ""
        if ins.startswith("push") or ins.startswith("stmdb") and args.startswith("sp!"):
            cur["frame"] += 4 * regs(args)[0]
        elif ins.startswith("vpush"):
            n, d = regs(args)
            cur["frame"] += (8 if d else 4) * n
        elif ins.startswith("sub") and re.match(r"sp, (sp, )?#", args):
            cur["frame"] += int(re.search(r"#(\d+)", args).group(1))
        elif ins.startswith("bl") and not ins.startswith("blx") or ins in ("b.w", "b"):
            m2 = re.match(r"([0-9a-f]+) <", args)
            if m2:
                cur["calls"].add(int(m2.group(1), 16))
    for f in funcs.values():
        f["calls"] = {t for t in f["calls"] if t in funcs and t != f["addr"]}
    return funcs


def deepest(funcs, root, skip=()):
    memo, onpath = {}, set()

    def go(a):
        if a in memo:
            return memo[a]
        if a in onpath:  # recursion: not followed again
            return 0, []
        onpath.add(a)
        best = (0, [])
        for t in funcs[a]["calls"]:
            if any(s in funcs[t]["name"] for s in skip):
                continue
            d = go(t)
            if d[0] > best[0]:
                best = d
        onpath.discard(a)
        memo[a] = (funcs[a]["frame"] + best[0], [a] + best[1])
        return memo[a]

    return go(root)


def short(name):
    name = re.sub(r"Cs[0-9A-Za-z]{11}_", "", name)
    return name if len(name) < 100 else "..." + name[-97:]


def main():
    args = [a for a in sys.argv[1:] if a != "-v"]
    verbose = "-v" in sys.argv
    elf = args[0] if args else ELF
    funcs = functions(elf)
    syms = subprocess.run(["arm-none-eabi-nm", elf], capture_output=True, text=True, check=True).stdout
    end = next(int(l.split()[0], 16) for l in syms.splitlines() if l.endswith(" _stack_end"))
    top = next(int(l.split()[0], 16) for l in syms.splitlines() if l.endswith(" _stack_start"))
    root = {}
    for k, pat in TASKS.items():
        hits = [a for a, f in funcs.items() if pat in f["name"]]
        if not hits:
            print(f"stackcheck: no {k} task in {elf}", file=sys.stderr)
            return 1
        root[k] = hits[0]
    fail = []

    def show(label, d, path):
        print(f"  {label:34s} {d:6d} B")
        if verbose:
            for a in path:
                print(f"      {funcs[a]['frame']:6d}  {short(funcs[a]['name'])}")

    print(f"stack room {top - end} B (statics end 0x{end:08x})")
    for k in ("ui", "radio", "input"):
        d, p = deepest(funcs, root[k])
        show(f"{k} task, deepest", d, p)
    steady = deepest(funcs, root["dsp"], DSP_RARE)
    show("dsp task, every block", *steady)
    afsk = deepest(funcs, root["dsp"], [s for s in DSP_RARE if s not in ("7Decoder3set", "8set_afsk")])
    show("dsp task, APRS decoder in or out", *afsk)
    show("dsp task, deepest (SSTV's decoder in)", *deepest(funcs, root["dsp"]))
    if steady[0] > DSP_STEADY_MAX:
        fail.append(f"the DSP task's path on every block is {steady[0]} B (at most {DSP_STEADY_MAX})")
    if afsk[0] > DSP_AFSK_SET_MAX:
        fail.append(f"the DSP task's path putting APRS's decoder in is {afsk[0]} B (at most {DSP_AFSK_SET_MAX})")
    for f in fail:
        print("stackcheck: " + f, file=sys.stderr)
    print("stackcheck: " + ("FAIL" if fail else "ok"))
    return 1 if fail else 0


if __name__ == "__main__":
    os.chdir(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
    sys.exit(main())
