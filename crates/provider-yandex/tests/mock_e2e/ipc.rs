//! Minimal framed `timbre-provider-v1` test driver spawning `provider-yandex`.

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
}

impl PluginHarness {
    pub(crate) fn spawn(env_vars: &[(&str, &str)]) -> Result<Self, String> {
        let bin = env!("CARGO_BIN_EXE_provider-yandex");
        let mut cmd = Command::new(bin);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (k, v) in env_vars {
            cmd.env(k, v);
        }
        let mut child = spawn(&mut cmd).map_err(|e| format!("spawn failed: {e}"))?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| "missing child stdin".to_owned())?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| "missing child stdout".to_owned())?;

        let host = HostHello {
            protocol: PROTOCOL_VERSION,
            max_data_frame: MAX_DATA_FRAME,
            initial_window: 262_144,
        };
        let host_bytes = serde_json::to_vec(&host).map_err(|e| format!("serialize hello: {e}"))?;
        let hello_frame = Frame::hello(&host_bytes).map_err(|e| format!("encode hello: {e}"))?;
        write_frame(&mut stdin, &hello_frame).map_err(|e| format!("write hello: {e}"))?;

        let resp_frame = read_frame(&mut stdout)
            .map_err(|e| format!("read hello: {e}"))?
            .ok_or_else(|| "plugin closed stdout before HELLO".to_owned())?;
        if resp_frame.header.frame_type != FrameType::Hello {
            return Err(format!(
                "expected HELLO, got {:?}",
                resp_frame.header.frame_type
            ));
        }
        let json_bytes = resp_frame
            .payload
            .strip_prefix(HELLO_MAGIC)
            .ok_or_else(|| "plugin HELLO missing magic prefix".to_owned())?;
        let hello: PluginHello =
            serde_json::from_slice(json_bytes).map_err(|e| format!("decode PluginHello: {e}"))?;
        Ok(Self {
            child,
            stdin,
            stdout,
            next_sid: 1,
            hello,
        })
    }

    pub(crate) fn rpc(
        &mut self,
        op: &str,
        account: Option<&AccountContext>,
        params: &Value,
    ) -> Result<Result<Value, Value>, String> {
        let sid = self.next_sid;
        self.next_sid = self.next_sid.saturating_add(2);
        let mut env = serde_json::Map::new();
        env.insert("op".to_owned(), Value::String(op.to_owned()));
        env.insert("deadline_ms".to_owned(), Value::from(5_000_u64));
        if let Some(acct) = account {
            let v = serde_json::to_value(acct).map_err(|e| format!("encode acct: {e}"))?;
            env.insert("account".to_owned(), v);
        }
        env.insert("params".to_owned(), params.clone());
        let payload =
            serde_json::to_vec(&Value::Object(env)).map_err(|e| format!("encode req: {e}"))?;
        let frame =
            Frame::new(FrameType::Req, 0, sid, payload).map_err(|e| format!("frame req: {e}"))?;
        write_frame(&mut self.stdin, &frame).map_err(|e| format!("write req: {e}"))?;

        let reply = read_frame(&mut self.stdout)
            .map_err(|e| format!("read resp: {e}"))?
            .ok_or_else(|| "plugin closed stdout before reply".to_owned())?;
        if reply.header.stream_id != sid {
            return Err(format!(
                "stream id mismatch: expected {sid}, got {}",
                reply.header.stream_id
            ));
        }
        let val: Value =
            serde_json::from_slice(&reply.payload).map_err(|e| format!("decode resp: {e}"))?;
        match reply.header.frame_type {
            FrameType::Resp => Ok(Ok(val)),
            FrameType::Err => Ok(Err(val)),
            other => Err(format!("unexpected frame type {other:?}")),
        }
    }
}

impl PluginHarness {
    /// Issue a `read` and drain `DATA` frames until `FLAG_END`, granting
    /// `WINDOW` credit as bytes arrive. Returns body bytes or the ERR payload.
    pub(crate) fn read_bytes(
        &mut self,
        account: Option<&AccountContext>,
        params: &Value,
    ) -> Result<Result<Vec<u8>, Value>, String> {
        let sid = self.next_sid;
        self.next_sid = self.next_sid.saturating_add(2);
        let mut env = serde_json::Map::new();
        env.insert("op".to_owned(), Value::String("read".to_owned()));
        env.insert("deadline_ms".to_owned(), Value::from(10_000_u64));
        if let Some(acct) = account {
            let v = serde_json::to_value(acct).map_err(|e| format!("encode acct: {e}"))?;
            env.insert("account".to_owned(), v);
        }
        env.insert("params".to_owned(), params.clone());
        let payload =
            serde_json::to_vec(&Value::Object(env)).map_err(|e| format!("encode req: {e}"))?;
        let frame =
            Frame::new(FrameType::Req, 0, sid, payload).map_err(|e| format!("frame req: {e}"))?;
        write_frame(&mut self.stdin, &frame).map_err(|e| format!("write req: {e}"))?;
        let mut body = Vec::new();
        loop {
            let reply = read_frame(&mut self.stdout)
                .map_err(|e| format!("read frame: {e}"))?
                .ok_or_else(|| "plugin closed stdout mid-read".to_owned())?;
            if reply.header.stream_id != sid {
                continue;
            }
            match reply.header.frame_type {
                FrameType::Data => {
                    body.extend_from_slice(&reply.payload);
                    let n = u32::try_from(reply.payload.len()).unwrap_or(0);
                    if n > 0 {
                        let win = Frame::window(sid, n).map_err(|e| format!("window: {e}"))?;
                        write_frame(&mut self.stdin, &win)
                            .map_err(|e| format!("write win: {e}"))?;
                    }
                    if reply.header.flags & FLAG_END != 0 {
                        return Ok(Ok(body));
                    }
                }
                FrameType::Err => {
                    let val: Value = serde_json::from_slice(&reply.payload)
                        .map_err(|e| format!("decode err: {e}"))?;
                    return Ok(Err(val));
                }
                FrameType::Resp => {}
                other => return Err(format!("unexpected frame {other:?}")),
            }
        }
    }
}

impl Drop for PluginHarness {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
