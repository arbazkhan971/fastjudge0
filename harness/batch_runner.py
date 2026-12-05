#!/usr/bin/env python3
"""Multi-case Python runner executed inside one isolate --cg sandbox.
Compiles the AST once, then os.fork()s a clean process per test case so
memory, globals, and sys.exit() stay strictly isolated between cases.
"""
import math
import os
import resource
import signal
import sys
import time
import traceback


def write_meta(path, status, exit_code=0, sig=0, cpu_ms=1, wall_ms=1, rss_kb=0):
    with open(path, "w", encoding="utf-8") as f:
        f.write(
            f"status={status}\n"
            f"exit={exit_code}\n"
            f"signal={sig}\n"
            f"cpu_ms={cpu_ms}\n"
            f"wall_ms={wall_ms}\n"
            f"rss_kb={rss_kb}\n"
        )


def main():
    if len(sys.argv) < 7:
        sys.stderr.write("Usage: batch_runner.py <script> <in_dir> <out_dir> <num_cases> <cpu_limit_s> <wall_limit_s>\n")
        sys.exit(2)

    script_path = sys.argv[1]
    in_dir = sys.argv[2]
    out_dir = sys.argv[3]
    num_cases = int(sys.argv[4])
    cpu_limit_s = float(sys.argv[5])
    wall_limit_s = float(sys.argv[6])

    with open(script_path, "rb") as f:
        src = f.read()

    try:
        code_obj = compile(src, os.path.basename(script_path), "exec")
    except Exception:
        tb = traceback.format_exc().encode("utf-8", errors="replace")
        for i in range(num_cases):
            open(os.path.join(out_dir, f"out_{i}.bin"), "wb").close()
            with open(os.path.join(out_dir, f"err_{i}.bin"), "wb") as ef:
                ef.write(tb)
            write_meta(os.path.join(out_dir, f"meta_{i}.txt"), "NZEC", exit_code=1, cpu_ms=5, wall_ms=5)
        return

    cpu_ceil = max(1, int(math.ceil(cpu_limit_s)))

    for i in range(num_cases):
        in_file = os.path.join(in_dir, f"in_{i}.txt")
        out_file = os.path.join(out_dir, f"out_{i}.bin")
        err_file = os.path.join(out_dir, f"err_{i}.bin")
        meta_file = os.path.join(out_dir, f"meta_{i}.txt")

        t0 = time.monotonic()
        pid = os.fork()
        if pid == 0:
            # Child process: redirect stdio, enforce per-case CPU limit, execute AST.
            try:
                os.setpgid(0, 0)
                resource.setrlimit(resource.RLIMIT_CPU, (cpu_ceil, cpu_ceil + 1))
                fd_in = os.open(in_file, os.O_RDONLY)
                fd_out = os.open(out_file, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o644)
                fd_err = os.open(err_file, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o644)
                os.dup2(fd_in, 0)
                os.dup2(fd_out, 1)
                os.dup2(fd_err, 2)
                for fd in (fd_in, fd_out, fd_err):
                    if fd > 2:
                        os.close(fd)

                sys.argv = [os.path.basename(script_path)]
                sys.stdin = os.fdopen(0, "r", encoding="utf-8", errors="replace", closefd=False)
                sys.stdout = os.fdopen(1, "w", encoding="utf-8", errors="replace", buffering=1, closefd=False)
                sys.stderr = os.fdopen(2, "w", encoding="utf-8", errors="replace", buffering=1, closefd=False)

                glb = {"__name__": "__main__", "__file__": os.path.basename(script_path)}
                code = 0
                try:
                    exec(code_obj, glb, glb)
                except SystemExit as se:
                    if se.code is None:
                        code = 0
                    elif isinstance(se.code, int):
                        code = se.code
                    else:
                        sys.stderr.write(str(se.code) + "\n")
                        code = 1
                except BaseException:
                    traceback.print_exc()
                    code = 1
                finally:
                    try:
                        sys.stdout.flush()
                        sys.stderr.flush()
                    except Exception:
                        pass
                os._exit(code & 0xFF)
            except BaseException:
                os._exit(1)

        # Parent process: wait with per-case wall timeout.
        deadline = t0 + wall_limit_s
        rusage = None
        wstatus = 0
        timed_out = False
        while True:
            wpid, st, ru = os.wait4(pid, os.WNOHANG)
            if wpid == pid:
                wstatus = st
                rusage = ru
                break
            if time.monotonic() >= deadline:
                timed_out = True
                try:
                    os.killpg(pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                _, st, ru = os.wait4(pid, 0)
                wstatus = st
                rusage = ru
                break
            time.sleep(0.002)
        try:
            os.killpg(pid, signal.SIGKILL)
        except OSError:
            pass

        wall_ms = max(1, int((time.monotonic() - t0) * 1000))
        cpu_ms = 1
        rss_kb = 0
        if rusage is not None:
            cpu_ms = max(1, int((rusage.ru_utime + rusage.ru_stime) * 1000))
            rss_kb = int(rusage.ru_maxrss)

        if timed_out:
            write_meta(meta_file, "TLE", exit_code=0, sig=9, cpu_ms=cpu_ms, wall_ms=wall_ms, rss_kb=rss_kb)
        elif os.WIFSIGNALED(wstatus):
            sig = os.WTERMSIG(wstatus)
            if sig == signal.SIGXCPU:
                write_meta(meta_file, "TLE", exit_code=0, sig=sig, cpu_ms=cpu_ms, wall_ms=wall_ms, rss_kb=rss_kb)
            else:
                write_meta(meta_file, "SG", exit_code=0, sig=sig, cpu_ms=cpu_ms, wall_ms=wall_ms, rss_kb=rss_kb)
        elif os.WIFEXITED(wstatus):
            rc = os.WEXITSTATUS(wstatus)
            st_str = "OK" if rc == 0 else "NZEC"
            write_meta(meta_file, st_str, exit_code=rc, sig=0, cpu_ms=cpu_ms, wall_ms=wall_ms, rss_kb=rss_kb)
        else:
            write_meta(meta_file, "NZEC", exit_code=1, sig=0, cpu_ms=cpu_ms, wall_ms=wall_ms, rss_kb=rss_kb)


if __name__ == "__main__":
    main()
