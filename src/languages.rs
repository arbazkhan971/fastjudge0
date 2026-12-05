use std::path::Path;
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeKind {
    Bash,       // 46
    C,          // 50
    Cpp,        // 54
    Go,         // 60
    Java,       // 62
    JavaScript, // 63
    Php,        // 68
    Python,     // 71
    Rust,       // 73
    TypeScript, // 74
    Sql,        // 82
    MultiFile,  // 89
    Extra,      // Judge0 1.13.1 table-driven native runtimes
}

#[derive(Clone, Copy, Debug)]
pub struct ExtraLangSpec {
    pub id: u32,
    pub name: &'static str,
    pub source_file: &'static str,
    pub probe_bin: &'static str,
    pub require_legacy: bool,
    pub compile_argv: &'static [&'static str],
    pub compile_is_shell_wrapper: bool,
    pub run_argv: &'static [&'static str],
    pub extra_env: &'static [(&'static str, &'static str)],
    pub min_run_procs: u32,
    pub compile_mem_kb: u64,
    pub min_run_file_size_kb: u64,
    pub min_run_mem_kb: u64,
}

#[derive(Clone, Debug)]
pub struct LanguageSpec {
    pub id: u32,
    pub name: &'static str,
    pub kind: NativeKind,
    pub source_file: &'static str,
    pub is_compiled: bool,
    pub extra: Option<&'static ExtraLangSpec>,
}

#[derive(Clone, Debug)]
pub struct ToolchainPaths {
    pub bash: &'static str,
    pub gcc: &'static str,
    pub gxx: &'static str,
    pub go: &'static str,
    pub javac: &'static str,
    pub java: &'static str,
    pub node: &'static str,
    pub php: &'static str,
    pub python3: &'static str,
    pub rustc: &'static str,
    pub tsc: &'static str,
    pub sqlite3: &'static str,
    pub ld_library_path: &'static str,
    pub fingerprint: String,
}

fn pick_bin(candidates: &[&'static str]) -> &'static str {
    for &p in candidates {
        if Path::new(p).exists() {
            return p;
        }
    }
    candidates[0]
}

fn is_legacy_runtime() -> bool {
    Path::new("/usr/local/openjdk13/bin/javac").exists()
}

static TOOLCHAINS: OnceLock<ToolchainPaths> = OnceLock::new();

pub fn toolchains() -> &'static ToolchainPaths {
    TOOLCHAINS.get_or_init(|| {
        let is_legacy = is_legacy_runtime();
        let profile = if is_legacy {
            "judge0-1.13.1"
        } else {
            "modern-ubuntu"
        };
        let gcc = pick_bin(&["/usr/local/gcc-9.2.0/bin/gcc", "/usr/bin/gcc"]);
        let gxx = pick_bin(&["/usr/local/gcc-9.2.0/bin/g++", "/usr/bin/g++"]);
        let ld_library_path = if Path::new("/usr/local/gcc-9.2.0/lib64").exists() {
            "/usr/local/gcc-9.2.0/lib64:/usr/local/gcc-9.2.0/lib"
        } else {
            "/usr/local/lib:/usr/lib/x86_64-linux-gnu:/usr/lib/aarch64-linux-gnu:/usr/lib"
        };
        ToolchainPaths {
            bash: pick_bin(&["/usr/local/bash-5.0/bin/bash", "/usr/bin/bash", "/bin/bash"]),
            gcc,
            gxx,
            go: pick_bin(&[
                "/usr/local/go-1.13.5/bin/go",
                "/usr/bin/go",
                "/usr/local/go/bin/go",
            ]),
            javac: pick_bin(&["/usr/local/openjdk13/bin/javac", "/usr/bin/javac"]),
            java: pick_bin(&["/usr/local/openjdk13/bin/java", "/usr/bin/java"]),
            node: pick_bin(&["/usr/local/node-12.14.0/bin/node", "/usr/bin/node"]),
            php: pick_bin(&["/usr/local/php-7.4.1/bin/php", "/usr/bin/php"]),
            python3: pick_bin(&["/usr/local/python-3.8.1/bin/python3", "/usr/bin/python3"]),
            rustc: pick_bin(&["/usr/local/rust-1.40.0/bin/rustc", "/usr/bin/rustc"]),
            tsc: pick_bin(&["/usr/bin/tsc", "/usr/local/bin/tsc"]),
            sqlite3: pick_bin(&["/usr/bin/sqlite3"]),
            ld_library_path,
            fingerprint: format!("{}:{}:{}", profile, gcc, std::env::consts::ARCH),
        }
    })
}

const DEFAULT_PATH_WITH_PROLOG: &str =
    "/usr/local/gprolog-1.4.5/gprolog-1.4.5/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

const EXTRA_SPECS: &[ExtraLangSpec] = &[
    ExtraLangSpec {
        id: 43,
        name: "Plain Text",
        source_file: "text.txt",
        probe_bin: "/bin/cat",
        require_legacy: true,
        compile_argv: &[],
        compile_is_shell_wrapper: false,
        run_argv: &["/bin/cat", "text.txt"],
        extra_env: &[],
        min_run_procs: 0,
        compile_mem_kb: 512_000,
        min_run_file_size_kb: 0,
        min_run_mem_kb: 0,
    },
    ExtraLangSpec {
        id: 44,
        name: "Executable",
        source_file: "a.out",
        probe_bin: "/bin/chmod",
        require_legacy: true,
        compile_argv: &[],
        compile_is_shell_wrapper: false,
        run_argv: &[
            "/usr/local/bash-5.0/bin/bash",
            "-c",
            "/bin/chmod +x ./a.out 2>/dev/null || true; exec ./a.out \"$@\"",
            "--",
        ],
        extra_env: &[],
        min_run_procs: 0,
        compile_mem_kb: 512_000,
        min_run_file_size_kb: 0,
        min_run_mem_kb: 0,
    },
    ExtraLangSpec {
        id: 45,
        name: "Assembly (NASM 2.14.02)",
        source_file: "main.asm",
        probe_bin: "/usr/local/nasm-2.14.02/bin/nasmld",
        require_legacy: true,
        compile_argv: &["/usr/local/nasm-2.14.02/bin/nasmld", "-f", "elf64"],
        compile_is_shell_wrapper: false,
        run_argv: &["./a.out"],
        extra_env: &[],
        min_run_procs: 0,
        compile_mem_kb: 512_000,
        min_run_file_size_kb: 0,
        min_run_mem_kb: 0,
    },
    ExtraLangSpec {
        id: 47,
        name: "Basic (FBC 1.07.1)",
        source_file: "main.bas",
        probe_bin: "/usr/local/fbc-1.07.1/bin/fbc",
        require_legacy: true,
        compile_argv: &["/usr/local/fbc-1.07.1/bin/fbc"],
        compile_is_shell_wrapper: false,
        run_argv: &["./main"],
        extra_env: &[],
        min_run_procs: 0,
        compile_mem_kb: 512_000,
        min_run_file_size_kb: 0,
        min_run_mem_kb: 0,
    },
    ExtraLangSpec {
        id: 48,
        name: "C (GCC 7.4.0)",
        source_file: "main.c",
        probe_bin: "/usr/local/gcc-7.4.0/bin/gcc",
        require_legacy: true,
        compile_argv: &["/usr/local/gcc-7.4.0/bin/gcc"],
        compile_is_shell_wrapper: false,
        run_argv: &["./a.out"],
        extra_env: &[],
        min_run_procs: 0,
        compile_mem_kb: 512_000,
        min_run_file_size_kb: 0,
        min_run_mem_kb: 0,
    },
    ExtraLangSpec {
        id: 49,
        name: "C (GCC 8.3.0)",
        source_file: "main.c",
        probe_bin: "/usr/local/gcc-8.3.0/bin/gcc",
        require_legacy: true,
        compile_argv: &["/usr/local/gcc-8.3.0/bin/gcc"],
        compile_is_shell_wrapper: false,
        run_argv: &["./a.out"],
        extra_env: &[],
        min_run_procs: 0,
        compile_mem_kb: 512_000,
        min_run_file_size_kb: 0,
        min_run_mem_kb: 0,
    },
    ExtraLangSpec {
        id: 51,
        name: "C# (Mono 6.6.0.161)",
        source_file: "Main.cs",
        probe_bin: "/usr/local/mono-6.6.0.161/bin/mcs",
        require_legacy: true,
        compile_argv: &["/usr/local/mono-6.6.0.161/bin/mcs"],
        compile_is_shell_wrapper: false,
        run_argv: &["/usr/local/mono-6.6.0.161/bin/mono", "Main.exe"],
        extra_env: &[],
        min_run_procs: 64,
        compile_mem_kb: 1_024_000,
        min_run_file_size_kb: 0,
        min_run_mem_kb: 0,
    },
    ExtraLangSpec {
        id: 52,
        name: "C++ (GCC 7.4.0)",
        source_file: "main.cpp",
        probe_bin: "/usr/local/gcc-7.4.0/bin/g++",
        require_legacy: true,
        compile_argv: &["/usr/local/gcc-7.4.0/bin/g++"],
        compile_is_shell_wrapper: false,
        run_argv: &["./a.out"],
        extra_env: &[(
            "LD_LIBRARY_PATH",
            "/usr/local/gcc-7.4.0/lib64:/usr/local/gcc-7.4.0/lib",
        )],
        min_run_procs: 0,
        compile_mem_kb: 512_000,
        min_run_file_size_kb: 0,
        min_run_mem_kb: 0,
    },
    ExtraLangSpec {
        id: 53,
        name: "C++ (GCC 8.3.0)",
        source_file: "main.cpp",
        probe_bin: "/usr/local/gcc-8.3.0/bin/g++",
        require_legacy: true,
        compile_argv: &["/usr/local/gcc-8.3.0/bin/g++"],
        compile_is_shell_wrapper: false,
        run_argv: &["./a.out"],
        extra_env: &[(
            "LD_LIBRARY_PATH",
            "/usr/local/gcc-8.3.0/lib64:/usr/local/gcc-8.3.0/lib",
        )],
        min_run_procs: 0,
        compile_mem_kb: 512_000,
        min_run_file_size_kb: 0,
        min_run_mem_kb: 0,
    },
    ExtraLangSpec {
        id: 55,
        name: "Common Lisp (SBCL 2.0.0)",
        source_file: "script.lisp",
        probe_bin: "/usr/local/sbcl-2.0.0/bin/sbcl",
        require_legacy: true,
        compile_argv: &[],
        compile_is_shell_wrapper: false,
        run_argv: &["/usr/local/sbcl-2.0.0/bin/sbcl", "--script", "script.lisp"],
        extra_env: &[("SBCL_HOME", "/usr/local/sbcl-2.0.0/lib/sbcl")],
        min_run_procs: 0,
        compile_mem_kb: 512_000,
        min_run_file_size_kb: 0,
        min_run_mem_kb: 0,
    },
    ExtraLangSpec {
        id: 56,
        name: "D (DMD 2.089.1)",
        source_file: "main.d",
        probe_bin: "/usr/local/d-2.089.1/linux/bin64/dmd",
        require_legacy: true,
        compile_argv: &["/usr/local/d-2.089.1/linux/bin64/dmd"],
        compile_is_shell_wrapper: false,
        run_argv: &["./main"],
        extra_env: &[],
        min_run_procs: 0,
        compile_mem_kb: 512_000,
        min_run_file_size_kb: 0,
        min_run_mem_kb: 0,
    },
    ExtraLangSpec {
        id: 57,
        name: "Elixir (1.9.4)",
        source_file: "script.exs",
        probe_bin: "/usr/local/elixir-1.9.4/bin/elixir",
        require_legacy: true,
        compile_argv: &[],
        compile_is_shell_wrapper: false,
        run_argv: &["/usr/local/elixir-1.9.4/bin/elixir", "script.exs"],
        extra_env: &[("LANG", "C.UTF-8"), ("LC_ALL", "C.UTF-8")],
        min_run_procs: 64,
        compile_mem_kb: 512_000,
        min_run_file_size_kb: 0,
        min_run_mem_kb: 0,
    },
    ExtraLangSpec {
        id: 58,
        name: "Erlang (OTP 22.2)",
        source_file: "main.erl",
        probe_bin: "/usr/local/erlang-22.2/bin/escript",
        require_legacy: true,
        compile_argv: &[],
        compile_is_shell_wrapper: false,
        run_argv: &[
            "/usr/local/bash-5.0/bin/bash",
            "-c",
            "/bin/sed -i '1s/^/\\n/' main.erl && exec /usr/local/erlang-22.2/bin/escript main.erl \"$@\"",
            "--",
        ],
        extra_env: &[],
        min_run_procs: 64,
        compile_mem_kb: 512_000,
        min_run_file_size_kb: 0,
        min_run_mem_kb: 0,
    },
    ExtraLangSpec {
        id: 59,
        name: "Fortran (GFortran 9.2.0)",
        source_file: "main.f90",
        probe_bin: "/usr/local/gcc-9.2.0/bin/gfortran",
        require_legacy: true,
        compile_argv: &["/usr/local/gcc-9.2.0/bin/gfortran"],
        compile_is_shell_wrapper: false,
        run_argv: &["./a.out"],
        extra_env: &[(
            "LD_LIBRARY_PATH",
            "/usr/local/gcc-9.2.0/lib64:/usr/local/gcc-9.2.0/lib",
        )],
        min_run_procs: 0,
        compile_mem_kb: 512_000,
        min_run_file_size_kb: 0,
        min_run_mem_kb: 0,
    },
    ExtraLangSpec {
        id: 61,
        name: "Haskell (GHC 8.8.1)",
        source_file: "main.hs",
        probe_bin: "/usr/local/ghc-8.8.1/bin/ghc",
        require_legacy: true,
        compile_argv: &["/usr/local/ghc-8.8.1/bin/ghc"],
        compile_is_shell_wrapper: false,
        run_argv: &["./main"],
        extra_env: &[],
        min_run_procs: 0,
        compile_mem_kb: 1_024_000,
        min_run_file_size_kb: 0,
        min_run_mem_kb: 0,
    },
    ExtraLangSpec {
        id: 64,
        name: "Lua (5.3.5)",
        source_file: "script.lua",
        probe_bin: "/usr/local/lua-5.3.5/luac53",
        require_legacy: true,
        compile_argv: &["/usr/local/lua-5.3.5/luac53"],
        compile_is_shell_wrapper: false,
        run_argv: &["/usr/local/lua-5.3.5/lua53", "./luac.out"],
        extra_env: &[],
        min_run_procs: 0,
        compile_mem_kb: 512_000,
        min_run_file_size_kb: 0,
        min_run_mem_kb: 0,
    },
    ExtraLangSpec {
        id: 65,
        name: "OCaml (4.09.0)",
        source_file: "main.ml",
        probe_bin: "/usr/local/ocaml-4.09.0/bin/ocamlc",
        require_legacy: true,
        compile_argv: &["/usr/local/ocaml-4.09.0/bin/ocamlc"],
        compile_is_shell_wrapper: false,
        run_argv: &["./a.out"],
        extra_env: &[],
        min_run_procs: 0,
        compile_mem_kb: 512_000,
        min_run_file_size_kb: 0,
        min_run_mem_kb: 0,
    },
    ExtraLangSpec {
        id: 66,
        name: "Octave (5.1.0)",
        source_file: "script.m",
        probe_bin: "/usr/local/octave-5.1.0/bin/octave-cli",
        require_legacy: true,
        compile_argv: &[],
        compile_is_shell_wrapper: false,
        run_argv: &[
            "/usr/local/octave-5.1.0/bin/octave-cli",
            "-q",
            "--no-gui",
            "--no-history",
            "script.m",
        ],
        extra_env: &[],
        min_run_procs: 64,
        compile_mem_kb: 512_000,
        min_run_file_size_kb: 0,
        min_run_mem_kb: 0,
    },
    ExtraLangSpec {
        id: 67,
        name: "Pascal (FPC 3.0.4)",
        source_file: "main.pas",
        probe_bin: "/usr/local/fpc-3.0.4/bin/fpc",
        require_legacy: true,
        compile_argv: &["/usr/local/fpc-3.0.4/bin/fpc"],
        compile_is_shell_wrapper: false,
        run_argv: &["./main"],
        extra_env: &[],
        min_run_procs: 0,
        compile_mem_kb: 512_000,
        min_run_file_size_kb: 0,
        min_run_mem_kb: 0,
    },
    ExtraLangSpec {
        id: 69,
        name: "Prolog (GNU Prolog 1.4.5)",
        source_file: "main.pro",
        probe_bin: "/usr/local/gprolog-1.4.5/gprolog-1.4.5/bin/gplc",
        require_legacy: true,
        compile_argv: &[
            "/usr/local/gprolog-1.4.5/gprolog-1.4.5/bin/gplc",
            "--no-top-level",
        ],
        compile_is_shell_wrapper: false,
        run_argv: &["./main"],
        extra_env: &[("PATH", DEFAULT_PATH_WITH_PROLOG)],
        min_run_procs: 0,
        compile_mem_kb: 512_000,
        min_run_file_size_kb: 0,
        min_run_mem_kb: 0,
    },
    ExtraLangSpec {
        id: 70,
        name: "Python (2.7.17)",
        source_file: "script.py",
        probe_bin: "/usr/local/python-2.7.17/bin/python2",
        require_legacy: true,
        compile_argv: &[],
        compile_is_shell_wrapper: false,
        run_argv: &["/usr/local/python-2.7.17/bin/python2", "script.py"],
        extra_env: &[],
        min_run_procs: 0,
        compile_mem_kb: 512_000,
        min_run_file_size_kb: 0,
        min_run_mem_kb: 0,
    },
    ExtraLangSpec {
        id: 72,
        name: "Ruby (2.7.0)",
        source_file: "script.rb",
        probe_bin: "/usr/local/ruby-2.7.0/bin/ruby",
        require_legacy: true,
        compile_argv: &[],
        compile_is_shell_wrapper: false,
        run_argv: &["/usr/local/ruby-2.7.0/bin/ruby", "script.rb"],
        extra_env: &[],
        min_run_procs: 0,
        compile_mem_kb: 512_000,
        min_run_file_size_kb: 0,
        min_run_mem_kb: 0,
    },
    ExtraLangSpec {
        id: 75,
        name: "C (Clang 7.0.1)",
        source_file: "main.c",
        probe_bin: "/usr/bin/clang-7",
        require_legacy: true,
        compile_argv: &["/usr/bin/clang-7"],
        compile_is_shell_wrapper: false,
        run_argv: &["./a.out"],
        extra_env: &[],
        min_run_procs: 0,
        compile_mem_kb: 512_000,
        min_run_file_size_kb: 0,
        min_run_mem_kb: 0,
    },
    ExtraLangSpec {
        id: 76,
        name: "C++ (Clang 7.0.1)",
        source_file: "main.cpp",
        probe_bin: "/usr/bin/clang++-7",
        require_legacy: true,
        compile_argv: &["/usr/bin/clang++-7"],
        compile_is_shell_wrapper: false,
        run_argv: &["./a.out"],
        extra_env: &[],
        min_run_procs: 0,
        compile_mem_kb: 512_000,
        min_run_file_size_kb: 0,
        min_run_mem_kb: 0,
    },
    ExtraLangSpec {
        id: 77,
        name: "COBOL (GnuCOBOL 2.2)",
        source_file: "main.cob",
        probe_bin: "/usr/local/gnucobol-2.2/bin/cobc",
        require_legacy: true,
        compile_argv: &["/usr/local/gnucobol-2.2/bin/cobc", "-free", "-x"],
        compile_is_shell_wrapper: false,
        run_argv: &["./main"],
        extra_env: &[("LD_LIBRARY_PATH", "/usr/local/gnucobol-2.2/lib")],
        min_run_procs: 0,
        compile_mem_kb: 512_000,
        min_run_file_size_kb: 0,
        min_run_mem_kb: 0,
    },
    ExtraLangSpec {
        id: 78,
        name: "Kotlin (1.3.70)",
        source_file: "Main.kt",
        probe_bin: "/usr/local/kotlin-1.3.70/bin/kotlinc",
        require_legacy: true,
        compile_argv: &["/usr/local/kotlin-1.3.70/bin/kotlinc"],
        compile_is_shell_wrapper: false,
        run_argv: &["/usr/local/kotlin-1.3.70/bin/kotlin", "MainKt"],
        extra_env: &[],
        min_run_procs: 64,
        compile_mem_kb: 1_024_000,
        min_run_file_size_kb: 0,
        min_run_mem_kb: 0,
    },
    ExtraLangSpec {
        id: 79,
        name: "Objective-C (Clang 7.0.1)",
        source_file: "main.m",
        probe_bin: "/usr/bin/clang-7",
        require_legacy: true,
        compile_argv: &[
            "/usr/local/bash-5.0/bin/bash",
            "-c",
            "exec /usr/bin/clang-7 $(gnustep-config --objc-flags | sed 's/-W[^ ]* //g') $(gnustep-config --base-libs | sed 's/-shared-libgcc//') -I/usr/lib/gcc/x86_64-linux-gnu/8/include main.m \"$@\"",
            "--",
        ],
        compile_is_shell_wrapper: true,
        run_argv: &["./a.out"],
        extra_env: &[],
        min_run_procs: 0,
        compile_mem_kb: 512_000,
        min_run_file_size_kb: 0,
        min_run_mem_kb: 0,
    },
    ExtraLangSpec {
        id: 80,
        name: "R (4.0.0)",
        source_file: "script.r",
        probe_bin: "/usr/local/r-4.0.0/bin/Rscript",
        require_legacy: true,
        compile_argv: &[],
        compile_is_shell_wrapper: false,
        run_argv: &["/usr/local/r-4.0.0/bin/Rscript", "script.r"],
        extra_env: &[],
        min_run_procs: 64,
        compile_mem_kb: 512_000,
        min_run_file_size_kb: 0,
        min_run_mem_kb: 0,
    },
    ExtraLangSpec {
        id: 81,
        name: "Scala (2.13.2)",
        source_file: "Main.scala",
        probe_bin: "/usr/local/scala-2.13.2/bin/scalac",
        require_legacy: true,
        compile_argv: &["/usr/local/scala-2.13.2/bin/scalac"],
        compile_is_shell_wrapper: false,
        run_argv: &["/usr/local/scala-2.13.2/bin/scala", "Main"],
        extra_env: &[],
        min_run_procs: 64,
        compile_mem_kb: 1_024_000,
        min_run_file_size_kb: 0,
        min_run_mem_kb: 0,
    },
    ExtraLangSpec {
        id: 83,
        name: "Swift (5.2.3)",
        source_file: "Main.swift",
        probe_bin: "/usr/local/swift-5.2.3/bin/swiftc",
        require_legacy: true,
        compile_argv: &["/usr/local/swift-5.2.3/bin/swiftc"],
        compile_is_shell_wrapper: false,
        run_argv: &["./Main"],
        extra_env: &[],
        min_run_procs: 64,
        compile_mem_kb: 1_024_000,
        min_run_file_size_kb: 0,
        min_run_mem_kb: 0,
    },
    ExtraLangSpec {
        id: 84,
        name: "Visual Basic.Net (vbnc 0.0.0.5943)",
        source_file: "Main.vb",
        probe_bin: "/usr/bin/vbnc",
        require_legacy: true,
        compile_argv: &["/usr/bin/vbnc"],
        compile_is_shell_wrapper: false,
        run_argv: &["/usr/bin/mono", "Main.exe"],
        extra_env: &[],
        min_run_procs: 64,
        compile_mem_kb: 1_024_000,
        min_run_file_size_kb: 0,
        min_run_mem_kb: 0,
    },
    ExtraLangSpec {
        id: 85,
        name: "Perl (5.28.1)",
        source_file: "script.pl",
        probe_bin: "/usr/bin/perl",
        require_legacy: true,
        compile_argv: &[],
        compile_is_shell_wrapper: false,
        run_argv: &["/usr/bin/perl", "script.pl"],
        extra_env: &[],
        min_run_procs: 0,
        compile_mem_kb: 512_000,
        min_run_file_size_kb: 0,
        min_run_mem_kb: 0,
    },
    ExtraLangSpec {
        id: 86,
        name: "Clojure (1.10.1)",
        source_file: "main.clj",
        probe_bin: "/usr/local/clojure-1.10.1/clojure.jar",
        require_legacy: true,
        compile_argv: &[],
        compile_is_shell_wrapper: false,
        run_argv: &[
            "/usr/local/bin/java",
            "-jar",
            "/usr/local/clojure-1.10.1/clojure.jar",
            "main.clj",
        ],
        extra_env: &[],
        min_run_procs: 64,
        compile_mem_kb: 512_000,
        min_run_file_size_kb: 0,
        min_run_mem_kb: 0,
    },
    ExtraLangSpec {
        id: 87,
        name: "F# (.NET Core SDK 3.1.202)",
        source_file: "script.fsx",
        probe_bin: "/usr/local/dotnet-sdk/dotnet",
        require_legacy: true,
        compile_argv: &[],
        compile_is_shell_wrapper: false,
        run_argv: &[
            "/usr/local/bash-5.0/bin/bash",
            "-c",
            "mkdir -p /tmp/.dotnet && touch /tmp/.dotnet/3.1.202.dotnetFirstUseSentinel && exec /usr/local/dotnet-sdk/dotnet fsi script.fsx \"$@\"",
            "--",
        ],
        extra_env: &[
            ("DOTNET_CLI_HOME", "/tmp"),
            ("DOTNET_CLI_TELEMETRY_OPTOUT", "1"),
            ("COMPlus_EnableDiagnostics", "0"),
        ],
        min_run_procs: 128,
        compile_mem_kb: 512_000,
        min_run_file_size_kb: 32_768,
        min_run_mem_kb: 256_000,
    },
    ExtraLangSpec {
        id: 88,
        name: "Groovy (3.0.3)",
        source_file: "script.groovy",
        probe_bin: "/usr/local/groovy-3.0.3/bin/groovyc",
        require_legacy: true,
        compile_argv: &["/usr/local/groovy-3.0.3/bin/groovyc"],
        compile_is_shell_wrapper: false,
        run_argv: &[
            "/usr/local/bin/java",
            "-cp",
            ".:/usr/local/groovy-3.0.3/lib/*",
            "script",
        ],
        extra_env: &[],
        min_run_procs: 64,
        compile_mem_kb: 1_024_000,
        min_run_file_size_kb: 0,
        min_run_mem_kb: 0,
    },
];

fn extra_is_active(spec: &ExtraLangSpec) -> bool {
    (!spec.require_legacy || is_legacy_runtime()) && Path::new(spec.probe_bin).exists()
}

pub fn lookup_native_language(id: u32) -> Option<LanguageSpec> {
    match id {
        46 => Some(LanguageSpec {
            id: 46,
            name: "Bash (5.0.0)",
            kind: NativeKind::Bash,
            source_file: "script.sh",
            is_compiled: false,
            extra: None,
        }),
        50 => Some(LanguageSpec {
            id: 50,
            name: "C (GCC 9.2.0)",
            kind: NativeKind::C,
            source_file: "main.c",
            is_compiled: true,
            extra: None,
        }),
        54 => Some(LanguageSpec {
            id: 54,
            name: "C++ (GCC 9.2.0)",
            kind: NativeKind::Cpp,
            source_file: "main.cpp",
            is_compiled: true,
            extra: None,
        }),
        60 => Some(LanguageSpec {
            id: 60,
            name: "Go (1.13.5)",
            kind: NativeKind::Go,
            source_file: "main.go",
            is_compiled: true,
            extra: None,
        }),
        62 => Some(LanguageSpec {
            id: 62,
            name: "Java (OpenJDK 13.0.1)",
            kind: NativeKind::Java,
            source_file: "Main.java",
            is_compiled: true,
            extra: None,
        }),
        63 => Some(LanguageSpec {
            id: 63,
            name: "JavaScript (Node.js 12.14.0)",
            kind: NativeKind::JavaScript,
            source_file: "script.js",
            is_compiled: false,
            extra: None,
        }),
        68 => Some(LanguageSpec {
            id: 68,
            name: "PHP (7.4.1)",
            kind: NativeKind::Php,
            source_file: "script.php",
            is_compiled: false,
            extra: None,
        }),
        71 => Some(LanguageSpec {
            id: 71,
            name: "Python (3.8.1)",
            kind: NativeKind::Python,
            source_file: "script.py",
            is_compiled: false,
            extra: None,
        }),
        73 => Some(LanguageSpec {
            id: 73,
            name: "Rust (1.40.0)",
            kind: NativeKind::Rust,
            source_file: "main.rs",
            is_compiled: true,
            extra: None,
        }),
        74 => Some(LanguageSpec {
            id: 74,
            name: "TypeScript (3.7.4)",
            kind: NativeKind::TypeScript,
            source_file: "script.ts",
            is_compiled: true,
            extra: None,
        }),
        82 => Some(LanguageSpec {
            id: 82,
            name: "SQL (SQLite 3.27.2)",
            kind: NativeKind::Sql,
            source_file: "script.sql",
            is_compiled: false,
            extra: None,
        }),
        89 => Some(LanguageSpec {
            id: 89,
            name: "Multi-file program",
            kind: NativeKind::MultiFile,
            source_file: "",
            is_compiled: false,
            extra: None,
        }),
        _ => EXTRA_SPECS
            .iter()
            .find(|s| s.id == id && extra_is_active(s))
            .map(|s| LanguageSpec {
                id: s.id,
                name: s.name,
                kind: NativeKind::Extra,
                source_file: s.source_file,
                is_compiled: !s.compile_argv.is_empty(),
                extra: Some(s),
            }),
    }
}

pub fn native_languages_json() -> serde_json::Value {
    let mut rows: Vec<(u32, &'static str)> = vec![
        (46, "Bash (5.0.0)"),
        (50, "C (GCC 9.2.0)"),
        (54, "C++ (GCC 9.2.0)"),
        (60, "Go (1.13.5)"),
        (62, "Java (OpenJDK 13.0.1)"),
        (63, "JavaScript (Node.js 12.14.0)"),
        (68, "PHP (7.4.1)"),
        (71, "Python (3.8.1)"),
        (73, "Rust (1.40.0)"),
        (74, "TypeScript (3.7.4)"),
        (82, "SQL (SQLite 3.27.2)"),
        (89, "Multi-file program"),
    ];
    for s in EXTRA_SPECS {
        if extra_is_active(s) {
            rows.push((s.id, s.name));
        }
    }
    rows.sort_by_key(|(id, _)| *id);
    serde_json::Value::Array(
        rows.into_iter()
            .map(|(id, name)| serde_json::json!({"id": id, "name": name}))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_twelve_native_languages_round_trip() {
        let ids = [46, 50, 54, 60, 62, 63, 68, 71, 73, 74, 82, 89];
        let json_list = native_languages_json();
        let arr = json_list.as_array().unwrap();
        for id in ids {
            let entry = arr
                .iter()
                .find(|item| item["id"].as_u64() == Some(id as u64))
                .expect("core language missing from native_languages_json");
            let spec = lookup_native_language(id).expect("native language missing");
            assert_eq!(spec.id, id);
            assert_eq!(spec.name, entry["name"].as_str().unwrap());
        }
        assert!(lookup_native_language(999).is_none());
    }

    #[test]
    fn all_forty_seven_judge0_specs_are_unique_and_valid() {
        let core_ids = [46u32, 50, 54, 60, 62, 63, 68, 71, 73, 74, 82, 89];
        let mut seen = std::collections::HashSet::new();
        for id in core_ids {
            assert!(seen.insert(id), "duplicate core id {}", id);
        }
        for s in EXTRA_SPECS {
            assert!(seen.insert(s.id), "duplicate language id {}", s.id);
            assert!(!s.name.is_empty());
            assert!(!s.source_file.is_empty());
            assert!(!s.probe_bin.is_empty());
            assert!(!s.run_argv.is_empty());
        }
        assert_eq!(seen.len(), 47);
        for expected_id in 43u32..=89 {
            assert!(
                seen.contains(&expected_id),
                "missing Judge0 ID {}",
                expected_id
            );
        }
    }
}
