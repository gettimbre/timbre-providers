//! Framed `timbre-provider-v1` host emulator for `provider-bandcamp`: unary RPC,
//! credit-granting `read`, and CAS replies to plugin `CredentialsUpdated`.

use serde_json::Value;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use timbre_provider_sdk::{
    AccountContext, FLAG_END, Frame, FrameType, HELLO_MAGIC, HostHello, MAX_DATA_FRAME,
    PROTOCOL_VERSION, PluginHello, read_frame, spawn, write_frame,
};

pub(crate) struct PluginHarness {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
    next_sid: u32,
    pub(crate) hello: PluginHello,
    /// Host answer to `CredentialsUpdated` (`{"accepted": ...}`).
    pub(crate) accept_credentials: bool,
    pub(crate) credential_updates: Vec<Value>,
}

pub(crate) enum Reply {
    Json(Value),
    Bytes(Vec<u8>),
}

impl PluginHarness {
    pub(crate) fn spawn(env_vars: &[(&str, &str)]) -> Result<Self, String> {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_provider-bandcamp"));
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (k, v) in env_vars {
            cmd.env(k, v);
        }
        let mut child = spawn(&mut cmd).map_err(|e| format!("spawn: {e}"))?;
        let mut stdin = child.stdin.take().ok_or("no stdin")?;
        let mut stdout = child.stdout.take().ok_or("no stdout")?;
        let host = HostHello {
            protocol: PROTOCOL_VERSION,
            max_data_frame: MAX_DATA_FRAME,
            initial_window: 262_144,
        };
        let bytes = serde_json::to_vec(&host).map_err(|e| e.to_string())?;
        let frame = Frame::hello(&bytes).map_err(|e| e.to_string())?;
        write_frame(&mut stdin, &frame).map_err(|e| e.to_string())?;
        let resp = read_frame(&mut stdout)
            .map_err(|e| e.to_string())?
            .ok_or("closed before HELLO")?;
        let json = resp
            .payload
            .strip_prefix(HELLO_MAGIC)
            .ok_or("HELLO missing magic")?;
        let hello: PluginHello = serde_json::from_slice(json).map_err(|e| e.to_string())?;
        Ok(Self {
            child,
            stdin,
            stdout,
            next_sid: 1,
            hello,
            accept_credentials: true,
            credential_updates: Vec::new(),
        })
    }

    fn send_req(
        &mut self,
        op: &str,
        account: Option<&AccountContext>,
        params: &Value,
    ) -> Result<u32, String> {
        let sid = self.next_sid;
        self.next_sid = self.next_sid.saturating_add(2);
        let mut env = serde_json::Map::new();
        env.insert("op".into(), Value::String(op.into()));
        env.insert("deadline_ms".into(), Value::from(15_000_u64));
        if let Some(a) = account {
            env.insert(
                "account".into(),
                serde_json::to_value(a).map_err(|e| e.to_string())?,
            );
        }
        env.insert("params".into(), params.clone());
        let payload = serde_json::to_vec(&Value::Object(env)).map_err(|e| e.to_string())?;
        let frame = Frame::new(FrameType::Req, 0, sid, payload).map_err(|e| e.to_string())?;
        write_frame(&mut self.stdin, &frame).map_err(|e| e.to_string())?;
        Ok(sid)
    }

    /// Drive one request to completion; `Ok(Err(v))` is a plugin ERR frame.
    pub(crate) fn call(
        &mut self,
        op: &str,
        account: Option<&AccountContext>,
        params: &Value,
    ) -> Result<Result<Reply, Value>, String> {
        let sid = self.send_req(op, account, params)?;
        let mut body: Option<Vec<u8>> = None;
        loop {
            let f = read_frame(&mut self.stdout)
                .map_err(|e| e.to_string())?
                .ok_or("plugin closed stdout")?;
            if f.header.frame_type == FrameType::CredentialsUpdated {
                let v: Value = serde_json::from_slice(&f.payload).map_err(|e| e.to_string())?;
                self.credential_updates.push(v);
                let ack = serde_json::json!({ "accepted": self.accept_credentials }).to_string();
                let r = Frame::resp(f.header.stream_id, FLAG_END, ack.into_bytes())
                    .map_err(|e| e.to_string())?;
                write_frame(&mut self.stdin, &r).map_err(|e| e.to_string())?;
                continue;
            }
            if f.header.stream_id != sid {
                continue;
            }
            match f.header.frame_type {
                FrameType::Resp if body.is_none() && f.header.flags & FLAG_END != 0 => {
                    let v = serde_json::from_slice(&f.payload).map_err(|e| e.to_string())?;
                    return Ok(Ok(Reply::Json(v)));
                }
                FrameType::Resp => {}
                FrameType::Err => {
                    let v = serde_json::from_slice(&f.payload).map_err(|e| e.to_string())?;
                    return Ok(Err(v));
                }
                FrameType::Data => {
                    let buf = body.get_or_insert_with(Vec::new);
                    buf.extend_from_slice(&f.payload);
                    if let Ok(n) = u32::try_from(f.payload.len())
                        && n > 0
                    {
                        let w = Frame::window(sid, n).map_err(|e| e.to_string())?;
                        write_frame(&mut self.stdin, &w).map_err(|e| e.to_string())?;
                    }
                    if f.header.flags & FLAG_END != 0 {
                        return Ok(Ok(Reply::Bytes(body.unwrap_or_default())));
                    }
                }
                other => return Err(format!("unexpected frame {other:?}")),
            }
        }
    }

    pub(crate) fn rpc(
        &mut self,
        op: &str,
        account: Option<&AccountContext>,
        params: &Value,
    ) -> Result<Result<Value, Value>, String> {
        Ok(match self.call(op, account, params)? {
            Ok(Reply::Json(v)) => Ok(v),
            Ok(Reply::Bytes(_)) => return Err(format!("{op} streamed bytes")),
            Err(e) => Err(e),
        })
    }

    pub(crate) fn read(
        &mut self,
        account: Option<&AccountContext>,
        params: &Value,
    ) -> Result<Result<Vec<u8>, Value>, String> {
        Ok(match self.call("read", account, params)? {
            Ok(Reply::Bytes(b)) => Ok(b),
            Ok(Reply::Json(v)) => return Err(format!("read returned JSON {v}")),
            Err(e) => Err(e),
        })
    }
}

impl Drop for PluginHarness {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
