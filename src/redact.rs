//! Filter complete diagnostic events, including GLib and dependency output.
use regex::Regex;
use std::{
    io::{
        self,
        Write,
    },
    sync::LazyLock,
};

pub fn redact(message: &str) -> String {
    // Drop the remainder of a sensitive line. Header values, JSON strings and
    // unquoted passwords may all contain spaces, quotes or delimiters.
    static SECRET: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r#"(?im)(api[_-]?key|(?:x-)?(?:emby|mediabrowser)-token|(?:proxy-|x-emby-)?authorization|access[_-]?token|token|password|(?:current|new)?pw)[\\"' \t]*(?:[:=]|%3[dDaA])[^\r\n]*"#
    ).unwrap()
    });
    static USERINFO: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)([a-z][a-z0-9+.-]*://|^|\s)[^/\s?#]+@").unwrap());
    let safe = USERINFO.replace_all(message, "${1}[redacted]@");
    SECRET.replace_all(&safe, "${1}=[redacted]").into_owned()
}

pub struct EventWriter<W: Write>(W, Vec<u8>);

impl<W: Write> EventWriter<W> {
    pub fn new(writer: W) -> Self {
        Self(writer, Vec::new())
    }
}

impl<W: Write> Write for EventWriter<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.1.write(data)
    }
    fn flush(&mut self) -> io::Result<()> {
        let data = std::mem::take(&mut self.1);
        self.0
            .write_all(redact(&String::from_utf8_lossy(&data)).as_bytes())?;
        self.0.flush()
    }
}

impl<W: Write> Drop for EventWriter<W> {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_diagnostic_events() {
        for message in [
            "https://host/video?x=y&API_KEY=private&more=1",
            "Authorization: Bearer private\r\nX-Emby-Token: private",
            "Proxy-Authorization: Basic private",
            r#"{"password":"some private text", "AccessToken":"private"}"#,
            r#"{"Pw":"private", "CurrentPw":"private"}"#,
            "socks5://private:p%40ss@host:80/",
            "proxy private:pass@host",
            "?api_key%3Dprivate",
        ] {
            assert!(!redact(message).contains("private"));
        }
        assert_eq!(redact("HTTP 401 Unauthorized"), "HTTP 401 Unauthorized");
        let mut log = Vec::new();
        {
            let mut writer = EventWriter::new(&mut log);
            writer.write_all(b"X-Emby-").unwrap();
            writer.write_all(b"Token: private").unwrap();
        }
        assert!(!String::from_utf8(log).unwrap().contains("private"));
    }
}
