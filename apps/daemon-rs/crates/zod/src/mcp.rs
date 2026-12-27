//! What the MCP SDK does with zod 3 schemas: `server/zod-compat.js` and `server/zod-json-schema-compat.js` of 1.29.
use crate::json_schema::{JsonSchemaOptions, PipeStrategy, zod_to_json_schema};
use crate::schema::{Kind, Schema, ZodRawShape};
use rt::json::Value;
use serde_json::json;

/// `objectFromShape(shape)`: `z.object(shape)`. An empty shape gives a zod 4 object, whose JSON Schema and error text differ.
pub fn object_from_shape(shape: &ZodRawShape) -> Schema {
    match shape.is_empty() {
        true => Kind::EmptyV4.into(),
        false => crate::z::object(shape.clone()),
    }
}
/// `normalizeObjectSchema(schema)`: the schema when it is an object, else `None` (listed as an object without properties).
pub fn normalize_object_schema(schema: &Schema) -> Option<&Schema> {
    matches!(schema.0.kind, Kind::Object(_) | Kind::EmptyV4).then_some(schema)
}
/// `toJsonSchemaCompat(schema, { strictUnions: true, pipeStrategy })`: `Input` for a tool's `inputSchema`, `Output` for its
/// `outputSchema`.
pub fn to_json_schema_compat(schema: &Schema, pipe_strategy: PipeStrategy) -> Value {
    match (&schema.0.kind, pipe_strategy) {
        (Kind::EmptyV4, PipeStrategy::Output) => json!({ "$schema": DRAFT_7, "type": "object", "properties": {}, "additionalProperties": false }),
        (Kind::EmptyV4, _) => json!({ "$schema": DRAFT_7, "type": "object", "properties": {} }),
        _ => zod_to_json_schema(schema, &JsonSchemaOptions { strict_unions: true, pipe_strategy, ..Default::default() }),
    }
}
const DRAFT_7: &str = "http://json-schema.org/draft-07/schema#";
/// `inputSchema` of a tool in `tools/list`.
pub fn tool_input_schema(schema: Option<&Schema>) -> Value {
    match schema.and_then(normalize_object_schema) {
        Some(schema) => to_json_schema_compat(schema, PipeStrategy::Input),
        None => json!({ "type": "object", "properties": {} }),
    }
}
