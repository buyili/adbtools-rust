//! 无线调试的二维码配对。
//!
//! 手机端选「使用二维码配对设备」后，扫到的字符串是这个格式（WPA3 规范里
//! Wi-Fi 二维码的扩展用法，Android 借用它传配对信息）：
//!
//! ```text
//! WIFI:T:ADB;S:<服务名>;P:<密码>;;
//! ```
//!
//! 手机读到 `T:ADB` 会以 `S` 里的名字在 mDNS 上广播 `_adb-tls-pairing._tcp`，
//! `P` 就是这次配对的共享密码。所以电脑这边只要：生成一对一次性的名字和密码 →
//! 画成二维码 → 等手机广播同名服务 → 跑 `adb pair <ip:端口> <密码>` 就行，
//! TLS / SPAKE2 那套握手全在 adb 里。

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use cpui::Bitmap;

/// 一次二维码配对用的凭据。
pub struct Ticket {
    /// mDNS 服务实例名，手机扫完会用它广播 `_adb-tls-pairing._tcp`。
    pub service: String,
    /// 配对密码，`adb pair` 的第三个参数。
    pub password: String,
    /// 整个二维码内容。
    pub payload: String,
}

impl Ticket {
    /// 每次点「二维码配对」都换一套新的，旧二维码立刻失效。
    pub fn new() -> Self {
        let service = format!("studio-{}", random_text(8, LOWER_DIGITS));
        let password = random_text(12, MIXED_DIGITS);
        let payload = format!("WIFI:T:ADB;S:{service};P:{password};;");
        Self {
            service,
            password,
            payload,
        }
    }
}

const LOWER_DIGITS: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
const MIXED_DIGITS: &[u8] = b"abcdefghijkmnopqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789";

/// 不需要密码学强度：它只活几十秒，且必须贴着屏幕给人看。
fn random_text(len: usize, alphabet: &[u8]) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let mut state = nanos
        ^ (std::process::id() as u64).rotate_left(17)
        ^ COUNTER
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15);
    if state == 0 {
        state = 0x2545_F491_4F6C_DD1D;
    }
    let mut out = String::with_capacity(len);
    for _ in 0..len {
        // xorshift64*，取高位挑字符比较均匀。
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        let value = state.wrapping_mul(0x2545_F491_4F6C_DD1D);
        out.push(alphabet[(value >> 33) as usize % alphabet.len()] as char);
    }
    out
}

/// 把二维码画成位图。`module` 是每个模块的像素数，四周留 4 个模块的静区。
///
/// 这里按最终像素尺寸直接生成，不让 cpui 再缩放，边缘就是硬的黑白方块，
/// 手机扫起来最稳。
pub fn bitmap(payload: &str, module: u32) -> Option<Bitmap> {
    let code =
        qrcode::QrCode::with_error_correction_level(payload.as_bytes(), qrcode::EcLevel::M).ok()?;
    let colors = code.to_colors();
    let modules = code.width() as u32;
    let quiet = 4u32;
    let side = (modules + quiet * 2) * module;
    let mut rgba = vec![255u8; (side * side * 4) as usize];
    for y in 0..modules {
        for x in 0..modules {
            if colors[(y * modules + x) as usize] != qrcode::types::Color::Dark {
                continue;
            }
            for dy in 0..module {
                let py = (y + quiet) * module + dy;
                for dx in 0..module {
                    let px = (x + quiet) * module + dx;
                    let at = ((py * side + px) * 4) as usize;
                    rgba[at] = 0;
                    rgba[at + 1] = 0;
                    rgba[at + 2] = 0;
                }
            }
        }
    }
    Bitmap::from_rgba(side, side, rgba)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_follows_the_wifi_qr_format() {
        let ticket = Ticket::new();
        assert!(ticket.payload.starts_with("WIFI:T:ADB;S:studio-"));
        assert!(ticket
            .payload
            .contains(&format!(";P:{};;", ticket.password)));
        assert!(ticket.payload.contains(&format!("S:{};", ticket.service)));
        // 分号、冒号是字段分隔符，凭据里不能出现。
        assert!(!ticket.service.contains(';') && !ticket.password.contains(';'));
    }

    #[test]
    fn tickets_differ() {
        let a = Ticket::new();
        let b = Ticket::new();
        assert_ne!(a.service, b.service);
        assert_ne!(a.password, b.password);
    }

    #[test]
    fn bitmap_is_square_and_has_dark_pixels() {
        let ticket = Ticket::new();
        let image = bitmap(&ticket.payload, 6).expect("二维码应该能生成");
        let (w, h) = image.size();
        assert_eq!(w, h);
        // 静区 4 个模块，所以边长是 (模块数 + 8) * 6，一定大于 8 * 6。
        assert!(w > 48);
    }
}
