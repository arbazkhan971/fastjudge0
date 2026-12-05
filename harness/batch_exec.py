#!/usr/bin/env python3
"""Multi-case native binary / SQLite runner inside one isolate --cg sandbox.
Mode 'bin': runs <target> (e.g. ./a.out) cleanly per test case with RLIMIT_CPU + wall timeout.
Mode 'sql': runs /usr/bin/sqlite3 against a fresh db.sqlite per test case feeding <target> (script.sql).
"""
import math
import os
import resource
import signal
import sys
import time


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


def run_child(argv, stdin_path, stdout_path, stderr_path, cpu_limit_s, wall_limit_s, extra_env=None):
    cpu_ceil = max(1, int(math.ceil(cpu_limit_s)))
    t0 = time.monotonic()
    pid = os.fork()
    if pid == 0:
        try:
            os.setpgid(0, 0)
            resource.setrlimit(resource.RLIMIT_CPU, (cpu_ceil, cpu_ceil + 1))
            fd_in = os.open(stdin_path, os.O_RDONLY)
            fd_out = os.open(stdout_path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o644)
            fd_err = os.open(stderr_path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o644)
            os.dup2(fd_in, 0)
            os.dup2(fd_out, 1)
            os.dup2(fd_err, 2)
            for fd in (fd_in, fd_out, fd_err):
                if fd > 2:
                    os.close(fd)
            env = dict(os.environ)
            if extra_env:
                env.update(extra_env)
            os.execvpe(argv[0], argv, env)
        except BaseException:
            os._exit(127)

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
    cpu_ms = max(1, int((rusage.ru_utime + rusage.ru_stime) * 1000)) if rusage else 1
    rss_kb = int(rusage.ru_maxrss) if rusage else 0
    return timed_out, wstatus, cpu_ms, wall_ms, rss_kb


def main():
    if len(sys.argv) < 8:
        sys.stderr.write("Usage: batch_exec.py <bin|sql> <target> <in_dir> <out_dir> <num_cases> <cpu_s> <wall_s> [extra_args...]\n")
        sys.exit(2)

    mode = sys.argv[1]
    target = sys.argv[2]
    in_dir = sys.argv[3]
    out_dir = sys.argv[4]
    num_cases = int(sys.argv[5])
    cpu_limit_s = float(sys.argv[6])
    wall_limit_s = float(sys.argv[7])
    extra_args = sys.argv[8:]

    extra_env = {"LD_LIBRARY_PATH": "/usr/local/gcc-9.2.0/lib64:/usr/local/gcc-9.2.0/lib"}

    for i in range(num_cases):
        in_file = os.path.join(in_dir, f"in_{i}.txt")
        out_file = os.path.join(out_dir, f"out_{i}.bin")
        err_file = os.path.join(out_dir, f"err_{i}.bin")
        meta_file = os.path.join(out_dir, f"meta_{i}.txt")

        if mode == "sql":
            if os.path.exists("db.sqlite"):
                try:
                    os.unlink("db.sqlite")
                except OSError:
                    pass
            argv = ["/usr/bin/sqlite3", "db.sqlite"]
            stdin_path = target
        else:
            argv = [target] + extra_args
            stdin_path = in_file

        timed_out, wstatus, cpu_ms, wall_ms, rss_kb = run_child(
            argv, stdin_path, out_file, err_file, cpu_limit_s, wall_limit_s, extra_env
        )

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
