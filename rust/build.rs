// Wbudowuje pliki interfejsu (../renderer i ../assets) w plik exe oraz dodaje ikonę do exe.
use std::{env, fs, path::Path};

fn walk(dir: &Path, prefix: &str, out: &mut Vec<(String, String)>) {
    for e in fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        let name = format!("{prefix}/{}", e.file_name().to_string_lossy());
        if p.is_dir() {
            walk(&p, &name, out);
        } else {
            out.push((name, p.to_string_lossy().replace('\\', "/")));
        }
    }
}

fn main() {
    let root = Path::new(&env::var("CARGO_MANIFEST_DIR").unwrap()).parent().unwrap().to_path_buf();
    let mut files = Vec::new();
    walk(&root.join("renderer"), "/renderer", &mut files);
    walk(&root.join("assets"), "/assets", &mut files);
    files.sort();
    let mut code = String::from("pub fn asset(path: &str) -> Option<&'static [u8]> {\n    Some(match path {\n");
    for (name, full) in &files {
        code += &format!("        {name:?} => include_bytes!({full:?}),\n");
        println!("cargo:rerun-if-changed={full}");
    }
    code += "        _ => return None,\n    })\n}\n";
    fs::write(Path::new(&env::var("OUT_DIR").unwrap()).join("assets.rs"), code).unwrap();
    println!("cargo:rerun-if-changed=../renderer");
    println!("cargo:rerun-if-changed=app.rc");
    embed_resource::compile("app.rc", embed_resource::NONE).manifest_optional().unwrap();
}
