mod binary;
mod json;
mod text;

pub(super) use self::binary::format_single_record_binary;
pub(super) use self::json::format_single_record_json;
pub(super) use self::text::format_single_record_text;
