//! `run/start` 随提问带来的图片：读文件、编码成消息里的图片，并生成落盘用的占位行
//!
//! 文件在 `run/start` 时、组装运行环境之前就读：读不到、太大都当作参数错误回给对端，
//! 不会建出会话，也不会把一个超大的文件整个读进内存。

use super::wire::ImageRef;
use baiji_ai::ImagePart;
use std::io::Read as _;
use std::path::Path;
use tokio_util::sync::CancellationToken;

/// 单张图片的大小上限（按文件大小，不是编码后的大小）
pub const MAX_IMAGE_BYTES: u64 = 20 * 1024 * 1024;
/// 一次提问最多带几张图片
pub const MAX_IMAGES: usize = 8;
/// 一次提问所有图片的大小总和上限（按文件大小）；防止几张大图合起来把内存和请求体撑爆
pub const MAX_TOTAL_IMAGE_BYTES: u64 = 40 * 1024 * 1024;
/// 接受的图片类型；对端声明的类型不在这里就拒绝，不去嗅探文件内容
pub const IMAGE_TYPES: &[&str] = &["image/png", "image/jpeg", "image/gif", "image/webp"];

/// 读文件、编码；任何一张失败就返回给人看的原因（英文，协议错误）
#[cfg(test)]
pub fn load_images(refs: &[ImageRef]) -> Result<Vec<ImagePart>, String> {
    load_images_cancellable(refs, &CancellationToken::new())
}

pub fn load_images_cancellable(
    refs: &[ImageRef],
    cancel: &CancellationToken,
) -> Result<Vec<ImagePart>, String> {
    let sizes = refs.iter().map(image_size).collect::<Result<Vec<_>, _>>()?;
    if sizes.iter().sum::<u64>() > MAX_TOTAL_IMAGE_BYTES {
        return Err("images too large in total (over 40 MB)".to_string());
    }
    let mut remaining = MAX_TOTAL_IMAGE_BYTES;
    let mut parts = Vec::with_capacity(refs.len());
    for (image, size) in refs.iter().zip(sizes) {
        if cancel.is_cancelled() {
            return Err("cancelled".into());
        }
        let bytes = read_image(image, size, remaining, cancel)?;
        remaining -= bytes.len() as u64;
        if cancel.is_cancelled() {
            return Err("cancelled".into());
        }
        parts.push(ImagePart::from_bytes(image.mime_type.clone(), &bytes));
    }
    Ok(parts)
}

fn unreadable(image: &ImageRef, e: std::io::Error) -> String {
    format!("cannot read image {}: {e}", image.path.display())
}

/// 文件大小；单张超过上限就拒绝，超大的文件一个字节也不读
fn image_size(image: &ImageRef) -> Result<u64, String> {
    let size = std::fs::metadata(&image.path)
        .map_err(|e| unreadable(image, e))?
        .len();
    if size > MAX_IMAGE_BYTES {
        return Err(too_large(&image.path));
    }
    Ok(size)
}

fn read_image(
    image: &ImageRef,
    size: u64,
    remaining: u64,
    cancel: &CancellationToken,
) -> Result<Vec<u8>, String> {
    let limit = MAX_IMAGE_BYTES.min(remaining);
    let mut bytes = Vec::with_capacity(size.min(limit) as usize);
    let mut file = std::fs::File::open(&image.path)
        .map_err(|e| unreadable(image, e))?
        .take(limit + 1);
    let mut chunk = [0u8; 64 * 1024];
    loop {
        if cancel.is_cancelled() {
            return Err("cancelled".into());
        }
        let n = match file.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(unreadable(image, e)),
        };
        bytes.extend_from_slice(&chunk[..n]);
    }
    if bytes.len() as u64 > MAX_IMAGE_BYTES {
        return Err(too_large(&image.path));
    }
    if bytes.len() as u64 > remaining {
        return Err("images too large in total (over 40 MB)".into());
    }
    Ok(bytes)
}

fn too_large(path: &Path) -> String {
    format!("image too large (over 20 MB): {}", path.display())
}

/// 提问 + 每张图一行占位：`<prompt>\n[图片：a.png]\n[图片：b.jpg]`；没有图片时原样返回 prompt。
///
/// 图片本身不落盘，会话里留下的就是这几行占位，之后的追问里模型看到的也是它们
pub fn input_with_placeholders(prompt: &str, refs: &[ImageRef]) -> String {
    let mut input = prompt.to_string();
    for image in refs {
        let name = image
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "image".to_string());
        input.push_str("\n[图片：");
        input.push_str(&name);
        input.push(']');
    }
    input
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image_ref(path: &Path, mime: &str) -> ImageRef {
        ImageRef {
            path: path.to_path_buf(),
            mime_type: mime.into(),
        }
    }

    #[test]
    fn image_loader_honors_cancellation_and_actual_remaining_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("image.png");
        std::fs::write(&path, b"abcdef").unwrap();
        let image = image_ref(&path, "image/png");
        let cancel = CancellationToken::new();
        let err = read_image(&image, 1, 4, &cancel).unwrap_err();
        assert!(err.contains("too large in total"));
        cancel.cancel();
        assert_eq!(read_image(&image, 6, 10, &cancel).unwrap_err(), "cancelled");
        assert_eq!(
            load_images_cancellable(&[image], &cancel).unwrap_err(),
            "cancelled"
        );
    }

    #[test]
    fn test_placeholders_and_loading() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.png");
        std::fs::write(&a, b"foo").unwrap();
        let refs = vec![image_ref(&a, "image/png")];
        assert_eq!(
            input_with_placeholders("这是什么", &refs),
            "这是什么\n[图片：a.png]"
        );
        assert_eq!(input_with_placeholders("hi", &[]), "hi");
        let parts = load_images(&refs).unwrap();
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].mime_type, "image/png");
        assert_eq!(&*parts[0].data, "Zm9v");
    }

    #[test]
    fn test_several_images_get_one_placeholder_line_each_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.png");
        let b = dir.path().join("b.jpg");
        std::fs::write(&a, b"foo").unwrap();
        std::fs::write(&b, b"fo").unwrap();
        let refs = vec![image_ref(&a, "image/png"), image_ref(&b, "image/jpeg")];
        assert_eq!(
            input_with_placeholders("看看", &refs),
            "看看\n[图片：a.png]\n[图片：b.jpg]"
        );
        let parts = load_images(&refs).unwrap();
        assert_eq!(
            parts
                .iter()
                .map(|p| (p.mime_type.as_str(), &*p.data))
                .collect::<Vec<_>>(),
            vec![("image/png", "Zm9v"), ("image/jpeg", "Zm8=")]
        );
        // 没有图片就是没有部件
        assert!(load_images(&[]).unwrap().is_empty());
    }

    #[test]
    fn test_placeholder_falls_back_to_image_without_a_file_name() {
        // `/` 没有文件名
        let refs = vec![image_ref(Path::new("/"), "image/png")];
        assert_eq!(input_with_placeholders("hi", &refs), "hi\n[图片：image]");
    }

    #[test]
    fn test_missing_and_oversized_images_are_refused_without_reading_them() {
        let dir = tempfile::tempdir().unwrap();

        // 不存在的路径
        let gone = dir.path().join("gone.png");
        let err = load_images(&[image_ref(&gone, "image/png")]).unwrap_err();
        assert!(
            err.starts_with(&format!("cannot read image {}: ", gone.display())),
            "{err}"
        );

        // 稀疏的大文件：只比上限多 1 字节，读之前按文件大小就拒绝
        let big = dir.path().join("big.png");
        std::fs::File::create(&big)
            .unwrap()
            .set_len(MAX_IMAGE_BYTES + 1)
            .unwrap();
        assert_eq!(
            load_images(&[image_ref(&big, "image/png")]).unwrap_err(),
            format!("image too large (over 20 MB): {}", big.display())
        );

        // 好图后面跟着一张坏图：整批失败，不返回部分结果
        let ok = dir.path().join("ok.png");
        std::fs::write(&ok, b"foo").unwrap();
        let err =
            load_images(&[image_ref(&ok, "image/png"), image_ref(&big, "image/png")]).unwrap_err();
        assert!(err.starts_with("image too large"), "{err}");
    }

    #[test]
    fn test_an_image_exactly_at_the_limit_is_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let edge = dir.path().join("edge.png");
        std::fs::File::create(&edge)
            .unwrap()
            .set_len(MAX_IMAGE_BYTES)
            .unwrap();
        let parts = load_images(&[image_ref(&edge, "image/png")]).unwrap();
        // 20 MiB 的零字节：base64 长度是 ceil(n / 3) * 4
        assert_eq!(parts[0].data.len() as u64, MAX_IMAGE_BYTES.div_ceil(3) * 4);
    }

    /// 造一个指定大小的稀疏文件：不占磁盘，读出来是零
    fn sparse_image(dir: &Path, name: &str, len: u64) -> std::path::PathBuf {
        let path = dir.join(name);
        std::fs::File::create(&path).unwrap().set_len(len).unwrap();
        path
    }

    #[test]
    fn test_images_exactly_at_the_total_limit_are_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let a = sparse_image(dir.path(), "a.png", MAX_IMAGE_BYTES);
        let b = sparse_image(dir.path(), "b.png", MAX_IMAGE_BYTES);
        // 两张刚好 20 MB，合计刚好 40 MB：每张都不超、合计也不超
        assert_eq!(2 * MAX_IMAGE_BYTES, MAX_TOTAL_IMAGE_BYTES);
        let parts = load_images(&[image_ref(&a, "image/png"), image_ref(&b, "image/png")]).unwrap();
        assert_eq!(parts.len(), 2);
    }

    #[test]
    fn test_images_over_the_total_limit_are_refused_before_reading_any_of_them() {
        let dir = tempfile::tempdir().unwrap();
        let a = sparse_image(dir.path(), "a.png", MAX_IMAGE_BYTES);
        let b = sparse_image(dir.path(), "b.png", MAX_IMAGE_BYTES);
        let c = sparse_image(dir.path(), "c.png", 1024 * 1024);
        let total_error = "images too large in total (over 40 MB)";

        // 每张都在单张上限内，合计 41 MB：读文件之前就拒绝
        let refs = [
            image_ref(&a, "image/png"),
            image_ref(&b, "image/png"),
            image_ref(&c, "image/png"),
        ];
        assert_eq!(load_images(&refs).unwrap_err(), total_error);

        // 一个读不了的目录排在最前面：真去读就会报 cannot read，报的是总和超限，说明一个文件也没读
        let mut with_unreadable = vec![image_ref(dir.path(), "image/png")];
        with_unreadable.extend(refs);
        assert_eq!(load_images(&with_unreadable).unwrap_err(), total_error);

        // 刚好超出 1 字节也拒绝
        let one = sparse_image(dir.path(), "one.png", 1);
        let err = load_images(&[
            image_ref(&a, "image/png"),
            image_ref(&b, "image/png"),
            image_ref(&one, "image/png"),
        ])
        .unwrap_err();
        assert_eq!(err, total_error);
    }

    #[cfg(unix)]
    #[test]
    fn test_reading_is_cut_off_at_the_limit_even_if_the_file_size_looks_small() {
        // /dev/zero 的文件大小是 0，却读不完：靠读时的上限截断，不会无限读下去
        let err = load_images(&[image_ref(Path::new("/dev/zero"), "image/png")]).unwrap_err();
        assert_eq!(err, "image too large (over 20 MB): /dev/zero");
    }

    #[test]
    fn test_a_directory_is_not_an_image() {
        let dir = tempfile::tempdir().unwrap();
        let err = load_images(&[image_ref(dir.path(), "image/png")]).unwrap_err();
        assert!(err.starts_with("cannot read image "), "{err}");
    }
}
