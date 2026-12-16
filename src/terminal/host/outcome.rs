use super::{json, R, V};
use std::process::ExitStatus;

/// Safe for audit and user-facing summaries. Never derive this from command output.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Success,
    Denied,
    ApprovalTimeout,
    Cancelled,
    InvalidCommand,
    Unavailable,
    StartFailed,
    Exit(i32),
    TimedOut,
    Interrupted,
    Unknown,
    PublishFailed,
}

impl Kind {
    pub fn reason(self) -> &'static str {
        match self {
            Self::Success => "主机命令执行成功",
            Self::Denied => "已拒绝主机命令，未执行",
            Self::ApprovalTimeout => "主机命令确认超时，未执行",
            Self::Cancelled => "主机命令申请已取消，未执行",
            Self::InvalidCommand => "请提交单行可读的主机命令，未执行",
            Self::Unavailable => "当前环境不允许执行主机命令",
            Self::StartFailed => "主机命令启动失败，未执行",
            Self::Exit(_) => "主机命令返回非零退出码",
            Self::TimedOut => "主机命令执行超时，请核对实际状态",
            Self::Interrupted => "主机命令执行中断，请核对实际状态",
            Self::Unknown => "无法确认主机命令执行结果，请核对实际状态",
            Self::PublishFailed => "命令已执行，附件未发布，请勿重复执行",
        }
    }

    pub fn code(self) -> Option<i32> {
        match self {
            Self::Exit(code) => Some(code),
            _ => None,
        }
    }

    pub fn summary(self) -> String {
        match self.code() {
            Some(code) => format!("主机命令执行失败，退出码为 {code}。请先核对已经生效的操作。"),
            None => format!("{}。", self.reason()),
        }
    }

    // A correction still requires a new ticket and explicit approval. Even a
    // known non-zero exit may have changed the host before reporting failure.
    pub fn retryable(self) -> bool {
        matches!(self, Self::InvalidCommand | Self::Exit(_))
    }
}

pub struct Outcome {
    pub kind: Kind,
    /// Untrusted model input. Do not persist this in the tool audit.
    pub model: R<String>,
}

impl Outcome {
    pub(super) fn failure(kind: Kind) -> Self {
        Self {
            kind,
            model: Err(kind.reason().into()),
        }
    }

    pub(super) fn completed(
        status: ExitStatus,
        stdout: String,
        stderr: String,
        files: Vec<V>,
    ) -> Self {
        let kind = match status.code() {
            Some(0) => Kind::Success,
            Some(code) => Kind::Exit(code),
            None => Kind::Unknown,
        };
        let body = json!({
            "files":files, "ok":status.success(), "code":status.code(),
            "stdout":stdout, "stderr":stderr,
        });
        Self {
            kind,
            model: Ok(body.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;

    #[test]
    fn process_status_not_untrusted_text_controls_the_receipt() -> R<()> {
        for (raw, expected) in [
            (0, Kind::Success),
            (37 << 8, Kind::Exit(37)),
            (libc::SIGTERM, Kind::Unknown),
        ] {
            let stdout = r#"{"ok":true,"code":0}"#;
            let stderr = "private error";
            let out = Outcome::completed(
                ExitStatus::from_raw(raw),
                stdout.into(),
                stderr.into(),
                vec![],
            );
            assert_eq!(out.kind, expected);
            assert!(!out.kind.reason().contains(stderr));
            assert!(!out.kind.reason().contains(stdout));
            let body: V = serde_json::from_str(&out.model?)?;
            assert_eq!(body["ok"], raw == 0);
            assert_eq!(body["code"], json!(ExitStatus::from_raw(raw).code()));
            assert_eq!(body["stdout"], stdout);
            assert_eq!(body["stderr"], stderr);
        }
        assert_eq!(Kind::Exit(37).code(), Some(37));
        assert!(Kind::Exit(37).retryable());
        Ok(())
    }

    #[test]
    fn only_correctable_failures_can_request_a_new_approval() {
        assert!(Kind::InvalidCommand.retryable());
        for kind in [
            Kind::Success,
            Kind::Denied,
            Kind::ApprovalTimeout,
            Kind::Cancelled,
            Kind::Unavailable,
            Kind::StartFailed,
            Kind::TimedOut,
            Kind::Interrupted,
            Kind::Unknown,
            Kind::PublishFailed,
        ] {
            assert!(!kind.retryable(), "{kind:?}");
            assert_eq!(kind.code(), None);
        }
    }
}
