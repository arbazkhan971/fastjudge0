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
}

#[derive(Clone, Debug)]
pub struct LanguageSpec {
    pub id: u32,
    pub name: &'static str,
    pub kind: NativeKind,
    pub source_file: &'static str,
    pub is_compiled: bool,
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

static TOOLCHAINS: OnceLock<ToolchainPaths> = OnceLock::new();

pub fn toolchains() -> &'static ToolchainPaths {
    TOOLCHAINS.get_or_init(|| {
        let is_legacy = Path::new("/usr/local/openjdk13/bin/javac").exists();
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

pub fn lookup_native_language(id: u32) -> Option<LanguageSpec> {
    match id {
        46 => Some(LanguageSpec {
            id: 46,
            name: "Bash (5.0.0)",
            kind: NativeKind::Bash,
            source_file: "script.sh",
            is_compiled: false,
        }),
        50 => Some(LanguageSpec {
            id: 50,
            name: "C (GCC 9.2.0)",
            kind: NativeKind::C,
            source_file: "main.c",
            is_compiled: true,
        }),
        54 => Some(LanguageSpec {
            id: 54,
            name: "C++ (GCC 9.2.0)",
            kind: NativeKind::Cpp,
            source_file: "main.cpp",
            is_compiled: true,
        }),
        60 => Some(LanguageSpec {
            id: 60,
            name: "Go (1.13.5)",
            kind: NativeKind::Go,
            source_file: "main.go",
            is_compiled: true,
        }),
        62 => Some(LanguageSpec {
            id: 62,
            name: "Java (OpenJDK 13.0.1)",
            kind: NativeKind::Java,
            source_file: "Main.java",
            is_compiled: true,
        }),
        63 => Some(LanguageSpec {
            id: 63,
            name: "JavaScript (Node.js 12.14.0)",
            kind: NativeKind::JavaScript,
            source_file: "script.js",
            is_compiled: false,
        }),
        68 => Some(LanguageSpec {
            id: 68,
            name: "PHP (7.4.1)",
            kind: NativeKind::Php,
            source_file: "script.php",
            is_compiled: false,
        }),
        71 => Some(LanguageSpec {
            id: 71,
            name: "Python (3.8.1)",
            kind: NativeKind::Python,
            source_file: "script.py",
            is_compiled: false,
        }),
        73 => Some(LanguageSpec {
            id: 73,
            name: "Rust (1.40.0)",
            kind: NativeKind::Rust,
            source_file: "main.rs",
            is_compiled: true,
        }),
        74 => Some(LanguageSpec {
            id: 74,
            name: "TypeScript (3.7.4)",
            kind: NativeKind::TypeScript,
            source_file: "script.ts",
            is_compiled: true,
        }),
        82 => Some(LanguageSpec {
            id: 82,
            name: "SQL (SQLite 3.27.2)",
            kind: NativeKind::Sql,
            source_file: "script.sql",
            is_compiled: false,
        }),
        89 => Some(LanguageSpec {
            id: 89,
            name: "Multi-file program",
            kind: NativeKind::MultiFile,
            source_file: "",
            is_compiled: false,
        }),
        _ => None,
    }
}

pub fn native_languages_json() -> serde_json::Value {
    serde_json::json!([
        {"id": 46, "name": "Bash (5.0.0)"},
        {"id": 50, "name": "C (GCC 9.2.0)"},
        {"id": 54, "name": "C++ (GCC 9.2.0)"},
        {"id": 60, "name": "Go (1.13.5)"},
        {"id": 62, "name": "Java (OpenJDK 13.0.1)"},
        {"id": 63, "name": "JavaScript (Node.js 12.14.0)"},
        {"id": 68, "name": "PHP (7.4.1)"},
        {"id": 71, "name": "Python (3.8.1)"},
        {"id": 73, "name": "Rust (1.40.0)"},
        {"id": 74, "name": "TypeScript (3.7.4)"},
        {"id": 82, "name": "SQL (SQLite 3.27.2)"},
        {"id": 89, "name": "Multi-file program"}
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_twelve_native_languages_round_trip() {
        let ids = [46, 50, 54, 60, 62, 63, 68, 71, 73, 74, 82, 89];
        let json_list = native_languages_json();
        let arr = json_list.as_array().unwrap();
        assert_eq!(arr.len(), ids.len());
        for (item, expected_id) in arr.iter().zip(ids.iter()) {
            let id = item["id"].as_u64().unwrap() as u32;
            assert_eq!(id, *expected_id);
            let spec = lookup_native_language(id).expect("native language missing");
            assert_eq!(spec.id, id);
            assert_eq!(spec.name, item["name"].as_str().unwrap());
        }
        assert!(lookup_native_language(999).is_none());
    }
}
