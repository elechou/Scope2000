use std::io::{Read, Write};
use std::time::Duration;

use thiserror::Error;

use crate::source::TransportEndpoint;

// serialport::Error 的 description 和 io::Error 的 Display 都来自系统 FormatMessageW,
// 语言跟随 Windows 显示语言;egui 只加载了拉丁字体,非英文会显示成方块。
// 这里只取错误类别枚举和错误码组成英文文本,不透传任何系统描述。
#[derive(Debug, Error)]
pub enum TransportError {
    #[error("could not open serial port {port} at {baud} baud: {reason}")]
    SerialOpen {
        port: String,
        baud: u32,
        reason: String,
    },
    #[error("serial port I/O failed: {0}")]
    Io(String),
    #[error("local byte-stream transport is reserved for the external bridge")]
    LocalStreamUnavailable,
}

impl From<std::io::Error> for TransportError {
    fn from(error: std::io::Error) -> Self {
        let kind = error.kind();
        Self::Io(match error.raw_os_error() {
            Some(code) => format!("{kind} (OS error {code})"),
            None => kind.to_string(),
        })
    }
}

fn open_error(port: &str, baud: u32, error: serialport::Error) -> TransportError {
    let reason = match error.kind {
        serialport::ErrorKind::NoDevice => {
            "the port does not exist or is in use by another application".to_owned()
        }
        serialport::ErrorKind::InvalidInput => "invalid port name or settings".to_owned(),
        serialport::ErrorKind::Unknown => "unknown error".to_owned(),
        serialport::ErrorKind::Io(kind) => kind.to_string(),
    };
    TransportError::SerialOpen {
        port: port.to_owned(),
        baud,
        reason,
    }
}

pub trait ByteTransport: Send {
    fn write_all(&mut self, data: &[u8]) -> Result<(), TransportError>;
    fn read(&mut self, data: &mut [u8]) -> Result<usize, TransportError>;
    fn label(&self) -> &str;
}

pub struct SerialTransport {
    port: Box<dyn serialport::SerialPort>,
    label: String,
}

impl SerialTransport {
    pub fn open(port: &str, baud: u32) -> Result<Self, TransportError> {
        let serial = serialport::new(port, baud)
            .timeout(Duration::from_millis(10))
            .open()
            .map_err(|error| open_error(port, baud, error))?;
        Ok(Self {
            port: serial,
            label: format!("{port} @ {baud}"),
        })
    }
}

impl ByteTransport for SerialTransport {
    fn write_all(&mut self, data: &[u8]) -> Result<(), TransportError> {
        self.port.write_all(data)?;
        self.port.flush()?;
        Ok(())
    }

    fn read(&mut self, data: &mut [u8]) -> Result<usize, TransportError> {
        match self.port.read(data) {
            Ok(count) => Ok(count),
            Err(error) if error.kind() == std::io::ErrorKind::TimedOut => Ok(0),
            Err(error) => Err(error.into()),
        }
    }

    fn label(&self) -> &str {
        &self.label
    }
}

pub fn open(endpoint: &TransportEndpoint) -> Result<Box<dyn ByteTransport>, TransportError> {
    match endpoint {
        TransportEndpoint::Serial { port, baud } => {
            Ok(Box::new(SerialTransport::open(port, *baud)?))
        }
        TransportEndpoint::LocalByteStream(_) => Err(TransportError::LocalStreamUnavailable),
    }
}

pub fn available_serial_ports() -> Vec<String> {
    serialport::available_ports()
        .map(|ports| ports.into_iter().map(|port| port.port_name).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    // 模拟中文 / 日文 Windows 返回的系统描述
    const LOCALIZED: [&str; 2] = ["拒绝访问。", "アクセスが拒否されました。"];

    #[test]
    fn serial_open_error_ignores_localized_description() {
        for description in LOCALIZED {
            let error = open_error(
                "COM7",
                115_200,
                serialport::Error::new(serialport::ErrorKind::NoDevice, description),
            );
            assert_eq!(
                error.to_string(),
                "could not open serial port COM7 at 115200 baud: \
                 the port does not exist or is in use by another application"
            );

            let error = open_error(
                "COM7",
                115_200,
                serialport::Error::new(
                    serialport::ErrorKind::Io(std::io::ErrorKind::Other),
                    description,
                ),
            );
            assert_eq!(
                error.to_string(),
                "could not open serial port COM7 at 115200 baud: other error"
            );
        }
    }

    #[test]
    fn io_error_ignores_localized_description() {
        for description in LOCALIZED {
            let text = TransportError::from(std::io::Error::other(description)).to_string();
            assert_eq!(text, "serial port I/O failed: other error");
        }

        // 带系统错误码时,std 的 Display 会按系统语言取描述,这里只能出现英文
        let text = TransportError::from(std::io::Error::from_raw_os_error(5)).to_string();
        assert!(text.is_ascii(), "{text}");
        assert!(text.starts_with("serial port I/O failed: "), "{text}");
        assert!(text.ends_with(" (OS error 5)"), "{text}");
    }

    #[test]
    fn opening_missing_port_reports_english() {
        // 走真实的系统调用:在中文 / 日文 Windows 上原先会带出本地化描述
        let error = match SerialTransport::open("Scope2000-missing-port", 115_200) {
            Ok(_) => panic!("missing port opened"),
            Err(error) => error,
        };
        let text = error.to_string();
        assert!(text.is_ascii(), "{text}");
        assert!(
            text.starts_with("could not open serial port Scope2000-missing-port at 115200 baud: "),
            "{text}"
        );
    }
}
