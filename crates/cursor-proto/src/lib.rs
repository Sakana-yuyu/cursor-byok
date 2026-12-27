//! Protobuf types generated from `proto/`, plus protojson conversion.

#![forbid(unsafe_code)]

use std::sync::LazyLock;

use prost::{Message, Name};
use prost_reflect::{DescriptorPool, DynamicMessage};

/// `agent.v1`: the protocol between the Cursor client and its agent backend.
pub mod agent {
    #[allow(clippy::all)]
    pub mod v1 {
        include!(concat!(env!("OUT_DIR"), "/agent.v1.rs"));
    }
}

/// `aiserver.v1`: Cursor's general backend services.
pub mod aiserver {
    #[allow(clippy::all)]
    pub mod v1 {
        include!(concat!(env!("OUT_DIR"), "/aiserver.v1.rs"));
    }
}

/// Descriptors of every compiled file, for reflection and protojson.
pub static DESCRIPTORS: LazyLock<DescriptorPool> = LazyLock::new(|| {
    DescriptorPool::decode(include_bytes!(concat!(env!("OUT_DIR"), "/descriptors.bin")).as_slice())
        .expect("build.rs writes a valid descriptor set")
});

/// Why a protojson conversion failed.
#[derive(Debug)]
pub enum JsonError {
    UnknownType(String),
    Protobuf(prost::DecodeError),
    Json(serde_json::Error),
}

impl std::fmt::Display for JsonError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownType(name) => write!(f, "unknown message type {name}"),
            Self::Protobuf(e) => write!(f, "decode protobuf: {e}"),
            Self::Json(e) => write!(f, "protojson: {e}"),
        }
    }
}

impl std::error::Error for JsonError {}

fn descriptor<M: Name>() -> Result<prost_reflect::MessageDescriptor, JsonError> {
    let name = M::full_name();
    DESCRIPTORS
        .get_message_by_name(&name)
        .ok_or(JsonError::UnknownType(name))
}

/// Encodes `message` with the protobuf JSON mapping (Go's `protojson.Marshal`).
pub fn to_json<M: Message + Name>(message: &M) -> Result<serde_json::Value, JsonError> {
    let dynamic = DynamicMessage::decode(descriptor::<M>()?, message.encode_to_vec().as_slice())
        .map_err(JsonError::Protobuf)?;
    serde_json::to_value(&dynamic).map_err(JsonError::Json)
}

/// `to_json` with Go's `UseProtoNames: true`: fields are written under
/// their proto names (`snake_case`) instead of the camelCase json names.
pub fn to_json_proto_names<M: Message + Name>(message: &M) -> Result<serde_json::Value, JsonError> {
    let dynamic = DynamicMessage::decode(descriptor::<M>()?, message.encode_to_vec().as_slice())
        .map_err(JsonError::Protobuf)?;
    let options = prost_reflect::SerializeOptions::new().use_proto_field_name(true);
    dynamic
        .serialize_with_options(serde_json::value::Serializer, &options)
        .map_err(JsonError::Json)
}

/// Decodes the protobuf JSON mapping (Go's `protojson.Unmarshal`).
pub fn from_json<M: Message + Name + Default>(json: serde_json::Value) -> Result<M, JsonError> {
    let dynamic = DynamicMessage::deserialize(descriptor::<M>()?, json).map_err(JsonError::Json)?;
    M::decode(dynamic.encode_to_vec().as_slice()).map_err(JsonError::Protobuf)
}
