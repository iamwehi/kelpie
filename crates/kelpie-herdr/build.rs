//! Generates Rust types from the committed herdr API schema snapshot.
//!
//! The schema (`herdr api schema --json`) wraps several JSON Schemas under `schemas.<name>`, each
//! with its own `$defs` referenced as `#/schemas/<name>/$defs/<Type>`. Every sub-schema is rewritten
//! to plain `#/$defs/<Type>` references and turned into one module with typify.

use std::{env, fs, path::PathBuf};

const SCHEMA: &str = "schema/herdr-api-0.9.5.schema.json";
const MODULES: [&str; 5] = [
    "request",
    "success_response",
    "error_response",
    "event",
    "subscription_event",
];

fn main() {
    println!("cargo::rerun-if-changed={SCHEMA}");
    let raw = fs::read_to_string(SCHEMA).expect("read herdr schema");
    let root: serde_json::Value = serde_json::from_str(&raw).expect("parse herdr schema");
    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));

    for name in MODULES {
        let sub = root["schemas"][name]
            .to_string()
            .replace(&format!("#/schemas/{name}/$defs/"), "#/$defs/");
        let schema: schemars::schema::RootSchema = serde_json::from_str(&sub).expect("sub-schema");
        let mut space = typify::TypeSpace::new(&typify::TypeSpaceSettings::default());
        space
            .add_root_schema(schema)
            .unwrap_or_else(|e| panic!("typify {name}: {e}"));
        let tokens = space
            .to_stream()
            .unwrap_or_else(|e| panic!("typify {name}: {e}"));
        let file: syn::File = syn::parse2(tokens).expect("generated code parses");
        fs::write(out.join(format!("{name}.rs")), prettyplease::unparse(&file))
            .expect("write generated module");
    }

    let protocol = root["protocol"].as_u64().expect("schema protocol");
    let schema_version = root["schema_version"]
        .as_u64()
        .expect("schema schema_version");
    fs::write(
        out.join("schema_meta.rs"),
        format!(
            "/// herdr binary protocol number the schema snapshot was taken from.\n\
             pub const SCHEMA_PROTOCOL: u32 = {protocol};\n\
             /// `schema_version` of the snapshot.\n\
             pub const SCHEMA_VERSION: u32 = {schema_version};\n"
        ),
    )
    .expect("write schema meta");
}
