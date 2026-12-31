//! Bounded conversions. Only validated file snapshots enter the decoders.
//! Document helpers receive fixed flags, never a user-supplied file name.
use super::*;
use std::{process::Stdio, time::Duration};
use tokio::{io::AsyncReadExt, process::Command};

fn error(code: &str) -> ActionStatus {
    ActionStatus::RejectedWith(json!({"code":code}))
}

async fn extract(
    program: &str,
    file: &tempfile::NamedTempFile,
    part: &[&str],
    pdf: bool,
) -> io::Result<String> {
    let mut cmd = Command::new(program);
    if pdf {
        cmd.args(part).arg(file.path()).arg("-");
    } else {
        cmd.arg("-p").arg(file.path()).args(part);
    }
    let mut child = cmd
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut bytes = Vec::new();
    child
        .stdout
        .take()
        .unwrap()
        .take(512 * 1024 + 1)
        .read_to_end(&mut bytes)
        .await?;
    if bytes.len() > 512 * 1024 {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    if !child.wait().await?.success() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    String::from_utf8(bytes).map_err(io::Error::other)
}
fn xml_lines(xml: &str, tag: &str) -> Vec<String> {
    let doc = scraper::Html::parse_fragment(xml);
    let sel = scraper::Selector::parse(tag).expect("fixed selector");
    doc.select(&sel)
        .map(|node| node.text().collect::<String>())
        .collect()
}
fn sheet(xml: &str, strings: &[String]) -> String {
    let doc = scraper::Html::parse_fragment(xml);
    let row = scraper::Selector::parse("row").unwrap();
    let cell = scraper::Selector::parse("c").unwrap();
    let value = scraper::Selector::parse("v, t").unwrap();
    doc.select(&row)
        .take(2048)
        .map(|r| {
            r.select(&cell)
                .take(128)
                .map(|c| {
                    let raw = c.select(&value).flat_map(|v| v.text()).collect::<String>();
                    let text = if c.attr("t") == Some("s") {
                        raw.parse::<usize>()
                            .ok()
                            .and_then(|i| strings.get(i))
                            .cloned()
                            .unwrap_or_default()
                    } else {
                        raw
                    };
                    format!(
                        "{}={}",
                        c.attr("r").unwrap_or(""),
                        text.chars().take(200).collect::<String>()
                    )
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect::<Vec<_>>()
        .join("\n")
}
async fn document(file: tempfile::NamedTempFile, ext: &str, page: u64) -> io::Result<String> {
    let n = page.to_string();
    match ext {
        "pdf" => {
            extract(
                "pdftotext",
                &file,
                &["-f", &n, "-l", &n, "-enc", "UTF-8"],
                true,
            )
            .await
        }
        "docx" => Ok(xml_lines(
            &extract("unzip", &file, &["word/document.xml"], false).await?,
            r"w\:p",
        )
        .join("\n")),
        "xlsx" => {
            let xml = extract(
                "unzip",
                &file,
                &[&format!("xl/worksheets/sheet{page}.xml")],
                false,
            )
            .await?;
            let raw = extract("unzip", &file, &["xl/sharedStrings.xml"], false)
                .await
                .unwrap_or_default();
            Ok(sheet(&xml, &xml_lines(&raw, "si")))
        }
        _ => Err(io::ErrorKind::Unsupported.into()),
    }
}

impl Workspace {
    pub async fn document_scoped(
        self: std::sync::Arc<Self>,
        origin: Scope,
        path: String,
        page: u64,
        offset: usize,
    ) -> ActionStatus {
        let Ok(physical) = self.resolve_physical(&origin, &path) else {
            return error("invalid_or_large_file");
        };
        self.document(physical, page, offset).await
    }

    pub async fn document(
        self: std::sync::Arc<Self>,
        path: String,
        page: u64,
        offset: usize,
    ) -> ActionStatus {
        let ext = path
            .rsplit('.')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let Ok(Ok(file)) = tokio::task::spawn_blocking(move || -> io::Result<_> {
            let source = self.snapshot_bounded::<{ 8 * 1024 * 1024 }>(&path)?;
            let mut file = tempfile::NamedTempFile::new()?;
            file.write_all(&source.bytes)?;
            Ok(file)
        })
        .await
        else {
            return error("invalid_or_large_file");
        };
        let text =
            match tokio::time::timeout(Duration::from_secs(8), document(file, &ext, page)).await {
                Ok(Ok(text)) => text,
                Ok(Err(e)) if e.kind() == io::ErrorKind::NotFound => {
                    return error("document_reader_unavailable");
                }
                _ => return error("unsupported_or_invalid_document"),
            };
        let body = text.chars().skip(offset).take(2000).collect::<String>();
        let next = offset + body.chars().count();
        ActionStatus::checked_output(
            json!({"untrusted_text":body,"page":page,"next_offset":(text.chars().count()>next).then_some(next)}),
            &json!({"type":"object"}),
        )
    }
    pub(super) fn edit_image_scoped(
        &self,
        origin: &Scope,
        path: &str,
        args: &Value,
    ) -> io::Result<Value> {
        let physical_src = self.resolve_physical(origin, path)?;
        let dest = args["destination"]
            .as_str()
            .ok_or(io::ErrorKind::InvalidInput)?;
        let physical_dest = self.resolve_physical(origin, dest)?;
        let mut routed_args = args.clone();
        routed_args["destination"] = json!(physical_dest);
        let mut res = self.edit_image(&physical_src, &routed_args)?;
        res["path"] = json!(dest);
        Ok(res)
    }

    pub(super) fn edit_image(&self, path: &str, args: &Value) -> io::Result<Value> {
        let src = self.snapshot_bounded::<{ 8 * 1024 * 1024 }>(path)?;
        let mut reader =
            image::ImageReader::new(io::Cursor::new(src.bytes)).with_guessed_format()?;
        let mut limits = image::Limits::default();
        limits.max_alloc = Some(40 * 1024 * 1024);
        limits.max_image_width = Some(8192);
        limits.max_image_height = Some(8192);
        reader.limits(limits);
        let mut img = reader.decode().map_err(io::Error::other)?;
        if u64::from(img.width()) * u64::from(img.height()) > 8_000_000 {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        if let Some(rect) = args["crop"].as_array() {
            let rect: Vec<_> = rect
                .iter()
                .filter_map(Value::as_u64)
                .map(|n| n as u32)
                .collect();
            let &[x, y, w, h] = rect.as_slice() else {
                return Err(io::ErrorKind::InvalidData.into());
            };
            if w == 0
                || h == 0
                || x.saturating_add(w) > img.width()
                || y.saturating_add(h) > img.height()
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
            img = img.crop_imm(x, y, w, h);
        }
        if let Some(side) = args["max_side"].as_u64().map(|s| s as u32)
            && img.width().max(img.height()) > side
        {
            img = img.thumbnail(side, side);
        }
        let dest = args["destination"]
            .as_str()
            .ok_or(io::ErrorKind::InvalidInput)?;
        let format = match dest
            .rsplit('.')
            .next()
            .unwrap_or_default()
            .to_lowercase()
            .as_str()
        {
            "png" => image::ImageFormat::Png,
            "webp" => image::ImageFormat::WebP,
            "jpg" | "jpeg" => image::ImageFormat::Jpeg,
            _ => return Err(io::ErrorKind::InvalidInput.into()),
        };
        let mut data = io::Cursor::new(Vec::new());
        if format == image::ImageFormat::Jpeg {
            img = image::DynamicImage::ImageRgb8(img.to_rgb8());
        }
        img.write_to(&mut data, format).map_err(io::Error::other)?;
        self.stage_attachment(dest, data.get_ref())?.publish_new()?;
        Ok(json!({"path":dest,"width":img.width(),"height":img.height(),"bytes":data.position()}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn handles_office_text_and_shared_strings() {
        assert_eq!(
            xml_lines("<w:p><w:t>A</w:t><w:t>猫</w:t></w:p>", r"w\:p"),
            ["A猫"]
        );
        assert_eq!(
            sheet(r#"<row><c r="B2" t="s"><v>0</v></c></row>"#, &["猫".into()]),
            "B2=猫"
        );
    }
    #[test]
    fn image_copy_never_overwrites_or_escapes() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = Workspace::open(tmp.path()).unwrap();
        image::RgbImage::new(20, 30)
            .save(tmp.path().join("in.png"))
            .unwrap();
        let args = json!({"destination":"out.webp","crop":[0,0,10,10],"max_side":5});
        assert_eq!(ws.edit_image("in.png", &args).unwrap()["width"], 5);
        assert!(ws.edit_image("in.png", &args).is_err());
        assert!(
            ws.edit_image("in.png", &json!({"destination":"../escape.png"}))
                .is_err()
        );
    }
}
