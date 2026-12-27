use std::{env, error::Error, fs, path::PathBuf};

use prost::Message;
use prost_types::{DescriptorProto, FileDescriptorSet};

/// Messages whose names differ only by case from a sibling, which would collide as
/// Rust types. The second field is the name used for code generation only.
const RENAMED: [(&str, &str); 2] = [
    ("MCPInstructions", "McpInstructionsUpper"),
    ("MCPResult", "McpResultUpper"),
];

fn main() -> Result<(), Box<dyn Error>> {
    let root = PathBuf::from("../../proto");
    let files = ["agent_v1.proto", "aiserver_v1.proto", "grok_composer.proto"];
    for file in files {
        println!("cargo:rerun-if-changed={}", root.join(file).display());
    }

    let descriptors = protox::compile(files, [&root])?;
    let out = PathBuf::from(env::var("OUT_DIR")?);
    fs::write(out.join("descriptors.bin"), descriptors.encode_to_vec())?;

    let mut config = prost_build::Config::new();
    config.enable_type_names();
    config.compile_fds(rename_colliding(descriptors))?;

    // The protobuf full names must stay those of the protocol.
    let generated = out.join("aiserver.v1.rs");
    let mut source = fs::read_to_string(&generated)?;
    for (original, renamed) in RENAMED {
        source = source.replace(&format!("\"{renamed}\""), &format!("\"{original}\""));
        source = source.replace(
            &format!("aiserver.v1.{renamed}\""),
            &format!("aiserver.v1.{original}\""),
        );
    }
    fs::write(generated, source)?;
    Ok(())
}

fn rename_colliding(mut set: FileDescriptorSet) -> FileDescriptorSet {
    for file in &mut set.file {
        let in_aiserver = file.package() == "aiserver.v1";
        for message in &mut file.message_type {
            if in_aiserver
                && let Some((_, renamed)) = RENAMED.iter().find(|(o, _)| message.name() == *o)
            {
                message.name = Some((*renamed).to_string());
            }
            rename_references(message);
        }
        for service in &mut file.service {
            for method in &mut service.method {
                method.input_type = method.input_type.take().map(rename_type);
                method.output_type = method.output_type.take().map(rename_type);
            }
        }
    }
    set
}

fn rename_references(message: &mut DescriptorProto) {
    for field in &mut message.field {
        field.type_name = field.type_name.take().map(rename_type);
    }
    message.nested_type.iter_mut().for_each(rename_references);
}

fn rename_type(name: String) -> String {
    for (original, renamed) in RENAMED {
        let from = format!(".aiserver.v1.{original}");
        if let Some(rest) = name.strip_prefix(&from)
            && (rest.is_empty() || rest.starts_with('.'))
        {
            return format!(".aiserver.v1.{renamed}{rest}");
        }
    }
    name
}
