use super::{Error, ROWS, Result, Session, Workspace, append, path};
use sha2::{Digest, Sha256};

impl Session<'_> {
    pub(super) fn evaluate(&mut self, steps: &[Vec<String>]) -> Result<String> {
        let mut stream = None;
        for step in steps {
            self.check()?;
            let (verb, words) = step.split_first().ok_or(Error::Invalid)?;
            let args: Vec<_> = words.iter().map(String::as_str).collect();
            if !Workspace::READ_COMMANDS.contains(&verb.as_str()) {
                return Err(Error::Unsupported);
            }
            let output = match verb.as_str() {
                "pwd" if stream.is_none() && args.is_empty() => "/\n".into(),
                "ls" | "tree" | "find" if stream.is_none() => self.walk(verb, &args)?,
                "diff" if stream.is_none() && args.len() == 2 => {
                    let left = decode(self.load(path(args[0])?)?)?;
                    let right = decode(self.load(path(args[1])?)?)?;
                    diff(&left, &right)?
                }
                "pwd" | "ls" | "tree" | "find" | "diff" => return Err(Error::Invalid),
                _ => self.filter(verb, &args, stream.take())?,
            };
            stream = Some(output);
        }
        self.check()?;
        stream.ok_or(Error::Invalid)
    }

    fn filter(&mut self, verb: &str, args: &[&str], input: Option<String>) -> Result<String> {
        let (option, files) = match (verb, args) {
            ("grep", ["-i", term, files @ ..]) => (Some(("-i", *term)), files),
            ("grep", [term, files @ ..]) if !term.starts_with('-') => (Some(("", *term)), files),
            ("grep", _) => return Err(Error::Invalid),
            ("head" | "tail", ["-n", count, files @ ..]) => (Some(("-n", *count)), files),
            ("wc", [flag @ ("-l" | "-w" | "-c"), files @ ..]) => (Some((*flag, "")), files),
            _ => (None, args),
        };
        let data = if let Some(input) = input {
            if !files.is_empty() {
                return Err(Error::Invalid);
            }
            input.into_bytes()
        } else {
            if files.is_empty() {
                return Err(Error::Invalid);
            }
            let mut bytes = Vec::new();
            for raw in files {
                for file in self.expand(raw)? {
                    if !bytes.is_empty() && !bytes.ends_with(b"\n") && verb == "grep" {
                        bytes.push(b'\n')
                    }
                    bytes.extend(self.load(&file)?);
                }
            }
            bytes
        };
        if verb == "sha256sum" {
            return Ok(format!("{:x}\n", Sha256::digest(&data)));
        }
        if verb == "wc" {
            let lines = data.iter().filter(|b| **b == b'\n').count();
            let words = String::from_utf8_lossy(&data).split_whitespace().count();
            let bytes = data.len();
            return Ok(match option {
                Some(("-l", _)) => format!("{lines}\n"),
                Some(("-w", _)) => format!("{words}\n"),
                Some(("-c", _)) => format!("{bytes}\n"),
                _ => format!("{lines} {words} {bytes}\n"),
            });
        }
        let text = decode(data)?;
        if verb == "cat" {
            return Ok(text);
        }
        let mut rows: Vec<_> = text.lines().collect();
        match verb {
            "head" | "tail" => {
                let n = option
                    .map_or("20", |(_, n)| n)
                    .parse::<usize>()
                    .ok()
                    .filter(|n| *n <= ROWS)
                    .ok_or(Error::Invalid)?;
                if verb == "head" {
                    rows.truncate(n)
                } else {
                    rows.drain(..rows.len().saturating_sub(n));
                }
            }
            "sort" => rows.sort_unstable(),
            "uniq" => rows.dedup(),
            "grep" => {
                let (flag, term) = option.ok_or(Error::Invalid)?;
                if flag == "-i" {
                    let key = term.to_lowercase();
                    rows.retain(|line| line.to_lowercase().contains(&key));
                } else {
                    rows.retain(|line| line.contains(term))
                }
            }
            _ => return Err(Error::Unsupported),
        }
        let mut out = String::new();
        for line in rows {
            append(&mut out, line)?;
            append(&mut out, "\n")?
        }
        Ok(out)
    }
}
fn decode(data: Vec<u8>) -> Result<String> {
    let text = String::from_utf8(data).map_err(|_| Error::Encoding)?;
    if text.contains('\0') {
        return Err(Error::Encoding);
    }
    if text.lines().take(ROWS + 1).count() > ROWS {
        return Err(Error::Limit);
    }
    Ok(text)
}

// Linear, positional comparison. Do not construct a quadratic edit matrix.
fn diff(left: &str, right: &str) -> Result<String> {
    let mut a = left.split_inclusive('\n');
    let mut b = right.split_inclusive('\n');
    let mut out = String::new();
    for pos in 1.. {
        let (old, new) = (a.next(), b.next());
        if old.is_none() && new.is_none() {
            break;
        }
        if old == new {
            continue;
        }
        append(&mut out, &format!("@@ {pos} @@\n"))?;
        for (prefix, value) in [("-", old), ("+", new)] {
            if let Some(line) = value {
                append(&mut out, prefix)?;
                append(&mut out, line)?;
                if !line.ends_with('\n') {
                    append(&mut out, " [no newline]\n")?
                }
            }
        }
    }
    Ok(out)
}
