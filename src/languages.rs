#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeKind {
    Bash,       // 46
    C,          // 50
    Cpp,        // 54
    Java,       // 62
    JavaScript, // 63
    Python,     // 71
    Sql,        // 82
}

#[derive(Clone, Debug)]
pub struct LanguageSpec {
    pub id: u32,
    pub name: &'static str,
    pub kind: NativeKind,
    pub source_file: &'static str,
    pub is_compiled: bool,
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
        71 => Some(LanguageSpec {
            id: 71,
            name: "Python (3.8.1)",
            kind: NativeKind::Python,
            source_file: "script.py",
            is_compiled: false,
        }),
        82 => Some(LanguageSpec {
            id: 82,
            name: "SQL (SQLite 3.27.2)",
            kind: NativeKind::Sql,
            source_file: "script.sql",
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
        {"id": 62, "name": "Java (OpenJDK 13.0.1)"},
        {"id": 63, "name": "JavaScript (Node.js 12.14.0)"},
        {"id": 71, "name": "Python (3.8.1)"},
        {"id": 82, "name": "SQL (SQLite 3.27.2)"}
    ])
}
