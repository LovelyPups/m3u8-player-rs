//! HTTP 层（等价原版 `httpGet` / `readResponse`，DESIGN §5.5）：
//! 固定默认头、重定向 ≤5、30s 超时、gzip/br/deflate 自动解压、非 2xx 报 `HTTP {code}`。

use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

use super::m3u8::Segment;

/// 与原版 DEFAULT_HEADERS 一致的浏览器标识。
const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
     (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";

pub struct HttpClient {
    client: reqwest::blocking::Client,
}

impl HttpClient {
    pub fn new() -> Result<Self, String> {
        let client = reqwest::blocking::Client::builder()
            .user_agent(USER_AGENT)
            .redirect(reqwest::redirect::Policy::limited(5))
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| format!("初始化 HTTP 客户端失败：{e}"))?;
        Ok(Self { client })
    }

    fn request(&self, url: &str) -> reqwest::blocking::RequestBuilder {
        self.client
            .get(url)
            .header("Accept", "*/*")
            .header("Accept-Language", "zh-CN,zh;q=0.9,en;q=0.8")
    }

    /// 取整个响应体（m3u8 / 密钥等小文件）。
    pub fn get_bytes(&self, url: &str) -> Result<Vec<u8>, String> {
        let resp = self
            .request(url)
            .send()
            .map_err(|e| format!("请求失败：{e}"))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(format!("HTTP {}", status.as_u16()));
        }
        resp.bytes()
            .map(|bytes| bytes.to_vec())
            .map_err(|e| format!("读取响应失败：{e}"))
    }

    /// 取文本（无效 UTF-8 按替换字符处理，等价 Node 的 `toString('utf-8')`）。
    pub fn get_text(&self, url: &str) -> Result<String, String> {
        let bytes = self.get_bytes(url)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// 下载分片到 `dest`，支持 `EXT-X-BYTERANGE`（Range 请求）。
    ///
    /// 服务器忽略 Range 返回 200 时，按字节范围手动切片，保证合并结果正确。
    pub fn download(&self, segment: &Segment, dest: &Path) -> Result<(), String> {
        let mut request = self.request(&segment.url);
        if let Some(range) = segment.byte_range {
            request = request.header(
                "Range",
                format!("bytes={}-{}", range.offset, range.end_inclusive()),
            );
        }
        let mut resp = request.send().map_err(|e| format!("请求失败：{e}"))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(format!("HTTP {}", status.as_u16()));
        }

        let mut file = std::fs::File::create(dest).map_err(|e| format!("创建文件失败：{e}"))?;
        let ignored_range = segment.byte_range.filter(|_| status.as_u16() == 200);

        if let Some(range) = ignored_range {
            let mut all = Vec::new();
            resp.read_to_end(&mut all)
                .map_err(|e| format!("读取响应失败：{e}"))?;
            let start = range.offset as usize;
            if start >= all.len() {
                return Err("字节范围超出响应长度".to_string());
            }
            let end = start.saturating_add(range.length as usize).min(all.len());
            file.write_all(&all[start..end])
                .map_err(|e| format!("写入失败：{e}"))?;
        } else {
            // 流式写盘：大分片不占内存。
            let mut buf = [0u8; 64 * 1024];
            loop {
                let n = resp
                    .read(&mut buf)
                    .map_err(|e| format!("读取响应失败：{e}"))?;
                if n == 0 {
                    break;
                }
                file.write_all(&buf[..n])
                    .map_err(|e| format!("写入失败：{e}"))?;
            }
        }
        Ok(())
    }
}

/// AES-128-CBC 解密（PKCS7 填充；少数源不填充时退回 NoPadding）。
pub fn decrypt_aes128(data: &[u8], key: &[u8], iv: &[u8; 16]) -> Result<Vec<u8>, String> {
    use aes::Aes128;
    use cbc::cipher::block_padding::{NoPadding, Pkcs7};
    use cbc::cipher::{BlockDecryptMut, KeyIvInit};

    type Aes128CbcDec = cbc::Decryptor<Aes128>;

    if data.is_empty() {
        return Ok(Vec::new());
    }
    if data.len() % 16 != 0 {
        return Err("AES-128 密文长度不是 16 的倍数".to_string());
    }

    let mut padded = data.to_vec();
    if let Ok(plain) = Aes128CbcDec::new_from_slices(key, iv)
        .map_err(|_| "AES-128 密钥/IV 长度错误".to_string())?
        .decrypt_padded_mut::<Pkcs7>(&mut padded)
    {
        return Ok(plain.to_vec());
    }

    let mut raw = data.to_vec();
    Aes128CbcDec::new_from_slices(key, iv)
        .map_err(|_| "AES-128 密钥/IV 长度错误".to_string())?
        .decrypt_padded_mut::<NoPadding>(&mut raw)
        .map(|plain| plain.to_vec())
        .map_err(|_| "AES-128 解密失败".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 用同一套 crate 加密再解密，验证 PKCS7 分支。
    #[test]
    fn aes128_roundtrip_with_pkcs7() {
        use aes::Aes128;
        use cbc::cipher::block_padding::Pkcs7;
        use cbc::cipher::{BlockEncryptMut, KeyIvInit};

        let key = [7u8; 16];
        let iv = [9u8; 16];
        let plain: &[u8] = b"hello hls segment, this is a test payload!";
        let mut buf = vec![0u8; plain.len() + 16];
        buf[..plain.len()].copy_from_slice(plain);
        let encrypted = cbc::Encryptor::<Aes128>::new_from_slices(&key, &iv)
            .unwrap()
            .encrypt_padded_mut::<Pkcs7>(&mut buf, plain.len())
            .unwrap()
            .to_vec();

        let decrypted = decrypt_aes128(&encrypted, &key, &iv).unwrap();
        assert_eq!(decrypted, plain);
    }

    #[test]
    fn aes128_roundtrip_without_padding() {
        use aes::Aes128;
        use cbc::cipher::block_padding::NoPadding;
        use cbc::cipher::{BlockEncryptMut, KeyIvInit};

        let key = [3u8; 16];
        let iv = [5u8; 16];
        let plain: &[u8] = b"exactly 16 bytes";
        let mut buf = plain.to_vec();
        let encrypted = cbc::Encryptor::<Aes128>::new_from_slices(&key, &iv)
            .unwrap()
            .encrypt_padded_mut::<NoPadding>(&mut buf, plain.len())
            .unwrap()
            .to_vec();

        let decrypted = decrypt_aes128(&encrypted, &key, &iv).unwrap();
        assert_eq!(decrypted, plain);
    }

    #[test]
    fn rejects_misaligned_ciphertext() {
        assert!(decrypt_aes128(&[1, 2, 3], &[0u8; 16], &[0u8; 16]).is_err());
    }
}
