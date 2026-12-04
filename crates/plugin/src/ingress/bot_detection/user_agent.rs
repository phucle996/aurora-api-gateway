use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum UaFamily {
    #[default]
    None = 0,
    Chrome = 1,
    Firefox = 2,
    Safari = 3,
    Edge = 4,
    Opera = 5,
    Brave = 6,
    SamsungInternet = 7,
    MobileSafari = 8,
    ChromeMobile = 9,
    AndroidWebView = 10,
    Curl = 11,
    Wget = 12,
    Httpie = 13,
    Postman = 14,
    Insomnia = 15,
    GoHttpClient = 16,
    PythonRequests = 17,
    PythonHttpx = 18,
    PythonAiohttp = 19,
    NodeUndici = 20,
    Axios = 21,
    RustReqwest = 22,
    RustHyper = 23,
    JavaHttpClient = 24,
    OkHttp = 25,
    GrpcGo = 26,
    GrpcJava = 27,
    GrpcC = 28,
    Tonic = 29,
    KubeProbe = 30,
    Prometheus = 31,
    Googlebot = 32,
    Custom = 33,
}

pub static UA_FAMILY_NAMES: [&str; 34] = [
    "none",
    "chrome",
    "firefox",
    "safari",
    "edge",
    "opera",
    "brave",
    "samsung",
    "mobile-safari",
    "chrome-mobile",
    "android-webview",
    "curl",
    "wget",
    "httpie",
    "postman",
    "insomnia",
    "go-http-client",
    "python-requests",
    "python-httpx",
    "python-aiohttp",
    "node-undici",
    "axios",
    "rust-reqwest",
    "rust-hyper",
    "java-http",
    "okhttp",
    "grpc-go",
    "grpc-java",
    "grpc-c",
    "tonic",
    "kube-probe",
    "prometheus",
    "googlebot",
    "custom",
];

impl UaFamily {
    pub const COUNT: usize = 34;

    #[inline(always)]
    pub const fn as_str(self) -> &'static str {
        UA_FAMILY_NAMES[self as usize]
    }
}

const _: () = assert!(UaFamily::COUNT == UA_FAMILY_NAMES.len());
const _: () = assert!(std::mem::size_of::<UaFamily>() == 1);

#[inline(always)]
fn parse_digits(bytes: &[u8]) -> u16 {
    let mut acc: u32 = 0;
    let mut digits = 0;
    for &d in bytes {
        if d.is_ascii_digit() {
            acc = acc.saturating_mul(10).saturating_add((d - b'0') as u32);
            digits += 1;
            if digits >= 5 {
                break;
            }
        } else {
            break;
        }
    }
    acc.min(u16::MAX as u32) as u16
}

#[inline(always)]
fn parse_major_after_slash(bytes: &[u8]) -> u16 {
    match memchr::memchr(b'/', bytes) {
        Some(pos) => parse_digits(&bytes[pos + 1..]),
        None => 0,
    }
}

#[inline(always)]
fn prefix_icase(ua: &[u8], prefix: &[u8]) -> bool {
    ua.len() >= prefix.len() && ua[..prefix.len()].eq_ignore_ascii_case(prefix)
}

#[inline(always)]
fn token_before_slash(ua: &[u8], slash: usize, tok: &[u8]) -> bool {
    let n = tok.len();
    slash >= n
        && ua[slash - n..slash].eq_ignore_ascii_case(tok)
        && (slash == n || !ua[slash - n - 1].is_ascii_alphanumeric())
}

#[inline]
fn contains_icase(haystack: &[u8], needle_lower: &[u8]) -> bool {
    let n = needle_lower.len();
    if haystack.len() < n || n == 0 {
        return false;
    }
    let first_lo = needle_lower[0];
    let first_hi = first_lo.to_ascii_uppercase();
    let end = haystack.len() - n;
    let mut i = 0;
    while i <= end {
        let Some(rel) = memchr::memchr2(first_lo, first_hi, &haystack[i..=end]) else {
            return false;
        };
        let pos = i + rel;
        if haystack[pos..pos + n].eq_ignore_ascii_case(needle_lower) {
            return true;
        }
        i = pos + 1;
    }
    false
}

#[inline]
fn has_webview_token(scope: &[u8]) -> bool {
    let len = scope.len();
    let mut i = 0;
    while i + 2 <= len {
        if (scope[i] == b'w' || scope[i] == b'W') && (scope[i + 1] == b'v' || scope[i + 1] == b'V')
        {
            let left_ok = i > 0 && (scope[i - 1] == b' ' || scope[i - 1] == b';');
            let right_ok = i + 2 == len || !scope[i + 2].is_ascii_alphanumeric();
            if left_ok && right_ok {
                return true;
            }
        }
        i += 1;
    }
    false
}

#[inline]
fn os_comment_scope(ua: &[u8]) -> &[u8] {
    if let Some(open) = memchr::memchr(b'(', ua)
        && let Some(rel_close) = memchr::memchr(b')', &ua[open + 1..])
    {
        return &ua[open + 1..open + 1 + rel_close];
    }
    ua
}

#[inline]
pub fn classify_user_agent(ua: &[u8]) -> (UaFamily, u16) {
    if ua.is_empty() {
        return (UaFamily::None, 0);
    }

    match ua[0] | 0x20 {
        b'c' if prefix_icase(ua, b"curl/") => {
            return (UaFamily::Curl, parse_digits(&ua[5..]));
        }
        b'g' => {
            if prefix_icase(ua, b"grpc-go/") {
                return (UaFamily::GrpcGo, parse_digits(&ua[8..]));
            }
            if prefix_icase(ua, b"grpc-java/") {
                return (UaFamily::GrpcJava, parse_digits(&ua[10..]));
            }
            if prefix_icase(ua, b"grpc-c/") {
                return (UaFamily::GrpcC, parse_digits(&ua[7..]));
            }
            if prefix_icase(ua, b"go-http-client/") {
                return (UaFamily::GoHttpClient, parse_digits(&ua[15..]));
            }
        }
        b't' if prefix_icase(ua, b"tonic/") => {
            return (UaFamily::Tonic, parse_digits(&ua[6..]));
        }
        b'k' if prefix_icase(ua, b"kube-probe/") => {
            return (UaFamily::KubeProbe, parse_digits(&ua[11..]));
        }
        b'p' => {
            if prefix_icase(ua, b"python-requests/") {
                return (UaFamily::PythonRequests, parse_digits(&ua[16..]));
            }
            if prefix_icase(ua, b"python-httpx/") {
                return (UaFamily::PythonHttpx, parse_digits(&ua[13..]));
            }
            if prefix_icase(ua, b"python-aiohttp/") {
                return (UaFamily::PythonAiohttp, parse_digits(&ua[15..]));
            }
            if prefix_icase(ua, b"postmanruntime/") {
                return (UaFamily::Postman, parse_digits(&ua[15..]));
            }
            if prefix_icase(ua, b"prometheus/") {
                return (UaFamily::Prometheus, parse_digits(&ua[11..]));
            }
        }
        b'r' if prefix_icase(ua, b"reqwest/") => {
            return (UaFamily::RustReqwest, parse_digits(&ua[8..]));
        }
        b'h' => {
            if prefix_icase(ua, b"hyper/") {
                return (UaFamily::RustHyper, parse_digits(&ua[6..]));
            }
            if prefix_icase(ua, b"httpie/") {
                return (UaFamily::Httpie, parse_digits(&ua[7..]));
            }
        }
        b'i' if prefix_icase(ua, b"insomnia/") => {
            return (UaFamily::Insomnia, parse_digits(&ua[9..]));
        }
        b'j' => {
            if prefix_icase(ua, b"java-http-client/") {
                return (UaFamily::JavaHttpClient, parse_digits(&ua[17..]));
            }
            if prefix_icase(ua, b"java/") {
                return (UaFamily::JavaHttpClient, parse_digits(&ua[5..]));
            }
        }
        b'o' if prefix_icase(ua, b"okhttp/") => {
            return (UaFamily::OkHttp, parse_digits(&ua[7..]));
        }
        b'u' if prefix_icase(ua, b"undici") => {
            return (UaFamily::NodeUndici, parse_major_after_slash(ua));
        }
        b'a' => {
            if prefix_icase(ua, b"axios/") {
                return (UaFamily::Axios, parse_digits(&ua[6..]));
            }
            if prefix_icase(ua, b"aiohttp/") {
                return (UaFamily::PythonAiohttp, parse_digits(&ua[8..]));
            }
        }
        b'w' if prefix_icase(ua, b"wget/") => {
            return (UaFamily::Wget, parse_digits(&ua[5..]));
        }
        _ => {}
    }

    let mut family = UaFamily::Custom;
    let mut version: u16 = 0;

    for slash in memchr::memchr_iter(b'/', ua) {
        if token_before_slash(ua, slash, b"edg")
            || token_before_slash(ua, slash, b"edga")
            || token_before_slash(ua, slash, b"edgios")
        {
            return (UaFamily::Edge, parse_digits(&ua[slash + 1..]));
        }
        if token_before_slash(ua, slash, b"opr") {
            return (UaFamily::Opera, parse_digits(&ua[slash + 1..]));
        }
        if token_before_slash(ua, slash, b"brave") {
            return (UaFamily::Brave, parse_digits(&ua[slash + 1..]));
        }
        if token_before_slash(ua, slash, b"samsungbrowser") {
            return (UaFamily::SamsungInternet, parse_digits(&ua[slash + 1..]));
        }
        if token_before_slash(ua, slash, b"firefox") || token_before_slash(ua, slash, b"fxios") {
            return (UaFamily::Firefox, parse_digits(&ua[slash + 1..]));
        }
        if token_before_slash(ua, slash, b"googlebot") {
            return (UaFamily::Googlebot, parse_digits(&ua[slash + 1..]));
        }
        if token_before_slash(ua, slash, b"aiohttp") {
            return (UaFamily::PythonAiohttp, parse_digits(&ua[slash + 1..]));
        }
        if token_before_slash(ua, slash, b"crios") {
            return (UaFamily::ChromeMobile, parse_digits(&ua[slash + 1..]));
        }
        if token_before_slash(ua, slash, b"chrome") {
            family = UaFamily::Chrome;
            version = parse_digits(&ua[slash + 1..]);
        } else if family == UaFamily::Custom && token_before_slash(ua, slash, b"version") {
            family = UaFamily::Safari;
            version = parse_digits(&ua[slash + 1..]);
        }
    }

    if family == UaFamily::Chrome {
        let scope = os_comment_scope(ua);
        if contains_icase(scope, b"android") {
            family = if has_webview_token(scope) {
                UaFamily::AndroidWebView
            } else {
                UaFamily::ChromeMobile
            };
        }
    } else if family == UaFamily::Safari {
        let scope = os_comment_scope(ua);
        if contains_icase(scope, b"iphone") || contains_icase(scope, b"ipad") {
            family = UaFamily::MobileSafari;
        }
    }

    (family, version)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_ua() {
        assert_eq!(
            classify_user_agent(b"Mozilla/5.0 (Windows NT 10.0) chrome/126.0.0.0 Safari/537.36"),
            (UaFamily::Chrome, 126)
        );
        assert_eq!(
            classify_user_agent(b"Mozilla/5.0 (X11; Linux x86_64) firefox/128.0"),
            (UaFamily::Firefox, 128)
        );
        assert_eq!(
            classify_user_agent(b"Mozilla/5.0 Chrome/131.0 edg/131.0.1"),
            (UaFamily::Edge, 131)
        );
        assert_eq!(
            classify_user_agent(b"Mozilla/5.0 (compatible; googlebot/2.1)"),
            (UaFamily::Googlebot, 2)
        );
        assert_eq!(
            classify_user_agent(b"Python/3.11 aiohttp/3.9.5"),
            (UaFamily::PythonAiohttp, 3)
        );
        assert_eq!(
            classify_user_agent(b"Mozilla/5.0 Chrome/120.0 Brave/120"),
            (UaFamily::Brave, 120)
        );
        assert_eq!(
            classify_user_agent(b"Mozilla/5.0 SamsungBrowser/23.0 Chrome/115.0"),
            (UaFamily::SamsungInternet, 23)
        );
        assert_eq!(
            classify_user_agent(b"Mozilla/5.0 (Linux; Android 13; Pixel 7; wv) Version/4.0 Chrome/114.0"),
            (UaFamily::AndroidWebView, 114)
        );
        assert_eq!(
            classify_user_agent(b"Mozilla/5.0 (Linux; Android 14; Pixel 8) Chrome/126.0"),
            (UaFamily::ChromeMobile, 126)
        );
        assert_eq!(
            classify_user_agent(b"Mozilla/5.0 (iPhone; CPU iPhone OS 17_0) Version/17.0 Safari/604.1"),
            (UaFamily::MobileSafari, 17)
        );
        assert_eq!(classify_user_agent(b"HTTPie/3.2.2"), (UaFamily::Httpie, 3));
        assert_eq!(classify_user_agent(b"insomnia/2023.5.8"), (UaFamily::Insomnia, 2023));
        assert_eq!(
            classify_user_agent(b"Java-http-client/17.0.8"),
            (UaFamily::JavaHttpClient, 17)
        );
        assert_eq!(classify_user_agent(b"curl/8.7.1"), (UaFamily::Curl, 8));
        assert_eq!(classify_user_agent(b""), (UaFamily::None, 0));
    }
}
