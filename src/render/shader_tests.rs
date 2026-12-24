//! Linux embeds the SPIR-V files in `shaders/`, which are generated from the
//! WGSL next to them; nothing else reads that WGSL. These tests tie the two
//! together on every OS, without a GPU.

use naga::back::spv;
use naga::front::wgsl;
use naga::valid::{Capabilities, ValidationFlags, Validator};

const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/src/render/shaders");

const REGENERATE: &str = "LITTY_WRITE_SPV=1 cargo test regenerate_spirv -- --ignored";

/// What one `.spv` file is built with, beyond SPIR-V 1.0 and naga's defaults.
struct Shader {
    name: &'static str,
    flags: spv::WriterFlags,
    /// naga's loop bounding and integer division checks.
    guards: bool,
}

const SHADERS: [Shader; 3] = [
    Shader { name: "image", flags: spv::WriterFlags::ADJUST_COORDINATE_SPACE, guards: true },
    Shader { name: "premultiply", flags: spv::WriterFlags::empty(), guards: true },
    Shader { name: "shader", flags: spv::WriterFlags::ADJUST_COORDINATE_SPACE, guards: false },
];

impl Shader {
    /// The SPIR-V bytes for this shader's WGSL file, or naga's diagnostic.
    fn compile(&self) -> Result<Vec<u8>, String> {
        let file = format!("{}.wgsl", self.name);
        let source = std::fs::read_to_string(format!("{DIR}/{file}")).map_err(|e| format!("{file}: {e}"))?;
        let module = wgsl::parse_str(&source).map_err(|e| e.emit_to_string_with_path(&source, &file))?;
        let info = Validator::new(ValidationFlags::all(), Capabilities::default())
            .validate(&module)
            .map_err(|e| e.emit_to_string_with_path(&source, &file))?;
        // Spelled out: naga's default flags differ between debug and release.
        let options = spv::Options {
            lang_version: (1, 0),
            flags: self.flags,
            force_loop_bounding: self.guards,
            emit_int_div_checks: self.guards,
            ..spv::Options::default()
        };
        let words = spv::write_vec(&module, &info, &options, None).map_err(|e| format!("{file}: {e}"))?;
        Ok(words.iter().flat_map(|word| word.to_le_bytes()).collect())
    }

    fn spv_path(&self) -> String {
        format!("{DIR}/{}.spv", self.name)
    }
}

#[test]
fn checked_in_spirv_matches_its_wgsl() {
    let stale: Vec<String> = SHADERS
        .iter()
        .filter_map(|shader| match shader.compile() {
            Err(diagnostic) => Some(diagnostic),
            Ok(built) => (std::fs::read(shader.spv_path()).ok() != Some(built))
                .then(|| format!("{0}.spv does not match {0}.wgsl; regenerate with `{REGENERATE}`", shader.name)),
        })
        .collect();
    assert!(stale.is_empty(), "\n{}", stale.join("\n"));
}

#[test]
fn every_wgsl_file_is_checked() {
    let mut found: Vec<String> = std::fs::read_dir(DIR)
        .expect("read shader directory")
        .map(|entry| entry.expect("dir entry").path())
        .filter(|path| path.extension().is_some_and(|e| e == "wgsl"))
        .map(|path| path.file_stem().expect("file name").to_string_lossy().into_owned())
        .collect();
    found.sort();
    let listed: Vec<&str> = SHADERS.iter().map(|shader| shader.name).collect();
    assert_eq!(found, listed, "list every WGSL file in SHADERS, sorted by name");
}

/// The variable keeps `--include-ignored` runs, as in CI, from rewriting the
/// files that they should check.
#[test]
#[ignore = "rewrites the checked-in .spv files"]
fn regenerate_spirv() {
    if std::env::var("LITTY_WRITE_SPV").as_deref() != Ok("1") {
        eprintln!("nothing written; run `{REGENERATE}`");
        return;
    }
    for shader in &SHADERS {
        let built = shader.compile().unwrap_or_else(|diagnostic| panic!("{diagnostic}"));
        std::fs::write(shader.spv_path(), built).expect("write SPIR-V");
    }
}
