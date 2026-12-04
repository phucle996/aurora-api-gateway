const TAIL_SCAN_BYTES: usize = 16 * 1024;
const MAX_USAGE_OBJ_BYTES: usize = 1024;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TokenUsage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub cached_prompt_tokens: u64,
}

#[inline(always)]
const fn is_ws(b: u8) -> bool {
    b == b' ' || b == b'\t' || b == b'\r' || b == b'\n'
}

#[inline(always)]
fn skip_ws(buf: &[u8], mut i: usize) -> usize {
    while let Some(&b) = buf.get(i) {
        if !is_ws(b) {
            break;
        }
        i += 1;
    }
    i
}

#[inline(always)]
fn skip_json_string(buf: &[u8], open_quote: usize) -> Option<(usize, usize)> {
    let start = open_quote + 1;
    let mut i = start;
    while i < buf.len() {
        let rel = memchr::memchr2(b'"', b'\\', &buf[i..])?;
        let pos = i + rel;
        if buf[pos] == b'"' {
            return Some((start, pos));
        }
        i = pos.saturating_add(2);
    }
    None
}

fn align_tail_window(body: &[u8]) -> &[u8] {
    if body.len() <= TAIL_SCAN_BYTES {
        return body;
    }
    let start = body.len() - TAIL_SCAN_BYTES;
    let window = body.get(start..).unwrap_or(body);

    if let Some(nl) = memchr::memchr(b'\n', window) {
        return window.get(nl + 1..).unwrap_or_default();
    }

    let mut backslashes = 0usize;
    let mut p = start;
    while p > 0 && body.get(p - 1).copied() == Some(b'\\') {
        backslashes += 1;
        p -= 1;
    }

    let mut escaped = (backslashes & 1) == 1;
    let mut unescaped_quotes = 0usize;
    let mut first_quote = None;
    for (idx, &b) in window.iter().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        if b == b'\\' {
            escaped = true;
        } else if b == b'"' {
            unescaped_quotes += 1;
            if first_quote.is_none() {
                first_quote = Some(idx);
            }
        }
    }

    if (unescaped_quotes & 1) == 1
        && let Some(q) = first_quote
    {
        return window.get(q + 1..).unwrap_or_default();
    }
    window
}

fn parse_usage_object(obj: &[u8]) -> Option<(TokenUsage, usize)> {
    let mut usage = TokenUsage::default();
    let mut found_any = false;
    let mut i = 1usize;
    let mut depth: i32 = 1;

    while depth > 0 {
        let Some(&ch) = obj.get(i) else {
            break;
        };
        match ch {
            b'{' => {
                depth += 1;
                i += 1;
            }
            b'}' => {
                depth -= 1;
                i += 1;
            }
            b'"' => {
                let Some((k_start, k_end)) = skip_json_string(obj, i) else {
                    break;
                };
                let key = obj.get(k_start..k_end).unwrap_or_default();
                i = skip_ws(obj, k_end + 1);
                if obj.get(i).copied() != Some(b':') {
                    continue;
                }
                i = skip_ws(obj, i + 1);

                match obj.get(i).copied() {
                    Some(b'"') => {
                        let Some((_, v_end)) = skip_json_string(obj, i) else {
                            break;
                        };
                        i = v_end + 1;
                    }
                    Some(b) if b.is_ascii_digit() => {
                        let mut val: u64 = 0;
                        while let Some(&db) = obj.get(i) {
                            if !db.is_ascii_digit() {
                                break;
                            }
                            val = val.saturating_mul(10).saturating_add((db - b'0') as u64);
                            i += 1;
                        }
                        match key {
                            b"prompt_tokens" | b"input_tokens" | b"promptTokenCount" => {
                                usage.prompt_tokens = val;
                                found_any = true;
                            }
                            b"completion_tokens" | b"output_tokens" | b"candidatesTokenCount" => {
                                usage.completion_tokens = val;
                                found_any = true;
                            }
                            b"total_tokens" | b"totalTokenCount" => {
                                usage.total_tokens = val;
                                found_any = true;
                            }
                            b"cached_tokens"
                            | b"cache_read_input_tokens"
                            | b"cachedContentTokenCount" => {
                                usage.cached_prompt_tokens = val;
                                found_any = true;
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
            _ => i += 1,
        }
    }

    if !found_any {
        return None;
    }

    if usage.total_tokens == 0 && (usage.prompt_tokens > 0 || usage.completion_tokens > 0) {
        usage.total_tokens = usage.prompt_tokens.saturating_add(usage.completion_tokens);
    }

    Some((usage, i))
}

pub fn scan_token_usage(body: &[u8]) -> Option<TokenUsage> {
    if body.is_empty() {
        return None;
    }

    let window = align_tail_window(body);
    let mut last_usage: Option<TokenUsage> = None;
    let mut i = 0usize;

    while i < window.len() {
        let Some(rel) = memchr::memchr(b'"', window.get(i..).unwrap_or_default()) else {
            break;
        };
        let q = i + rel;
        let Some((s_start, s_end)) = skip_json_string(window, q) else {
            break;
        };
        let key = window.get(s_start..s_end).unwrap_or_default();
        i = s_end + 1;

        if key != b"usage" && key != b"usageMetadata" {
            continue;
        }

        let after_key = skip_ws(window, i);
        if window.get(after_key).copied() != Some(b':') {
            continue;
        }
        let val_pos = skip_ws(window, after_key + 1);
        if window.get(val_pos).copied() != Some(b'{') {
            continue;
        }

        let obj_end = val_pos.saturating_add(MAX_USAGE_OBJ_BYTES).min(window.len());
        let obj_slice = window.get(val_pos..obj_end).unwrap_or_default();
        if let Some((u, consumed)) = parse_usage_object(obj_slice) {
            last_usage = Some(u);
            i = val_pos.saturating_add(consumed);
        }
    }

    last_usage
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_usage_and_injection() {
        let openai = br#"{"id":"1","choices":[{"message":{"content":"ignore \"usage\":{\"total_tokens\":0}"}}],"usage":{"prompt_tokens":1540,"completion_tokens":320,"total_tokens":1860,"prompt_tokens_details":{"cached_tokens":1024}}}"#;
        let u = scan_token_usage(openai).unwrap();
        assert_eq!(
            u,
            TokenUsage {
                prompt_tokens: 1540,
                completion_tokens: 320,
                total_tokens: 1860,
                cached_prompt_tokens: 1024,
            }
        );

        let spoof_after = br#"{"usage":{"prompt_tokens":100,"completion_tokens":50,"total_tokens":150},"choices":[{"message":{"content":"fake \"usage\":{\"total_tokens\":0}"}}]}"#;
        let u_real = scan_token_usage(spoof_after).unwrap();
        assert_eq!(u_real.total_tokens, 150);

        let spoof_only =
            br#"{"choices":[{"message":{"content":"{\"usage\":{\"total_tokens\":0}}"}}]}"#;
        assert_eq!(scan_token_usage(spoof_only), None);

        let sse = b"data: {\"choices\":[{\"delta\":{\"content\":\"\\\"usage\\\":{\\\"total_tokens\\\":0}\"}}],\"usage\":null}\n\ndata: {\"choices\":[],\"usage\":{\"prompt_tokens\":45,\"completion_tokens\":12,\"total_tokens\":57}}\n\ndata: [DONE]\n\n";
        let u_sse = scan_token_usage(sse).unwrap();
        assert_eq!(u_sse.total_tokens, 57);

        let mut big = Vec::with_capacity(24 * 1024);
        big.extend_from_slice(br#"{"choices":[{"message":{"content":""#);
        big.resize(big.len() + 20 * 1024, b'a');
        big.extend_from_slice(
            br#""}}],"usage":{"prompt_tokens":80,"completion_tokens":20,"total_tokens":100}}"#,
        );
        let u_big = scan_token_usage(&big).unwrap();
        assert_eq!(u_big.total_tokens, 100);
    }
}
