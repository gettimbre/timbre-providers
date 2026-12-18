//! Minimal framed `timbre-provider-v1` test driver spawning `provider-soundcloud`.

use serde_json::Value;
use std::io::Read as _;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use timbre_provider_sdk::{
    AccountContext, FLAG_END, Frame, FrameType, HELLO_MAGIC, HostHello, MAX_DATA_FRAME,
    PROTOCOL_VERSION, PluginHello, read_frame, spawn, write_frame,
};

pub(crate) struct TimedStreamResult {
    pub(crate) header: Option<Value>,
    pub(crate) bytes: Vec<u8>,
    pub(crate) error: Option<Value>,
}

pub(crate) struct PluginHarness {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
    stderr_buf: Arc<Mutex<String>>,
    stderr_thread: Option<JoinHandle<()>>,
    next_sid: u32,
    pub(crate) hello: PluginHello,
}

impl PluginHarness {
    pub(crate) fn spawn(env_vars: &[(&str, &str)]) -> Result<Self, String> {
        let bin = env!("CARGO_BIN_EXE_provider-soundcloud");
        let mut cmd = Command::new(bin);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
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
        let stderr_buf = Arc::new(Mutex::new(String::new()));
        let stderr_thread = child.stderr.take().map(|mut pipe| {
            let buf = Arc::clone(&stderr_buf);
            thread::spawn(move || {
                let mut tmp = [0_u8; 4096];
                while let Ok(n) = pipe.read(&mut tmp) {
                    if n == 0 {
                        break;
                    }
                    if let Some(slice) = tmp.get(..n) {
                        let text = String::from_utf8_lossy(slice);
                        buf.lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .push_str(&text);
                    }
                }
            })
        });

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
            stderr_buf,
            stderr_thread,
            next_sid: 1,
            hello,
        })
    }

    pub(crate) fn stderr_text(&self) -> String {
        self.stderr_buf
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn rpc(
        &mut self,
        op: &str,
        account: Option<&AccountContext>,
        params: &Value,
    ) -> Result<Result<Value, Value>, String> {
        let sid = self.send_req(op, account, params, 10_000)?;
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

    /// Execute a streaming `timed` RPC, collecting the initial `RESP` header,
    /// all `DATA` payload bytes (replenishing flow-control `WINDOW` credits),
    /// and any terminal `ERR` frame.
    pub(crate) fn timed_stream(
        &mut self,
        account: Option<&AccountContext>,
        params: &Value,
    ) -> Result<TimedStreamResult, String> {
        let sid = self.send_req("timed", account, params, 15_000)?;
        let mut header: Option<Value> = None;
        let mut bytes = Vec::new();
        let mut unacked: u32 = 0;

        loop {
            let frame = read_frame(&mut self.stdout)
                .map_err(|e| format!("read stream frame: {e}"))?
                .ok_or_else(|| "plugin closed stdout mid-stream".to_owned())?;
            if frame.header.stream_id != sid {
                return Err(format!(
                    "stream id mismatch: expected {sid}, got {}",
                    frame.header.stream_id
                ));
            }
            match frame.header.frame_type {
                FrameType::Resp => {
                    let val: Value = serde_json::from_slice(&frame.payload)
                        .map_err(|e| format!("decode stream header: {e}"))?;
                    header = Some(val);
                    if (frame.header.flags & FLAG_END) != 0 {
                        return Ok(TimedStreamResult {
                            header,
                            bytes,
                            error: None,
                        });
                    }
                }
                FrameType::Data => {
                    let n = u32::try_from(frame.payload.len()).unwrap_or(u32::MAX);
                    bytes.extend_from_slice(&frame.payload);
                    unacked = unacked.saturating_add(n);
                    if (frame.header.flags & FLAG_END) != 0 {
                        return Ok(TimedStreamResult {
                            header,
                            bytes,
                            error: None,
                        });
                    }
                    if unacked >= 65_536 {
                        let win = Frame::window(sid, unacked)
                            .map_err(|e| format!("encode window: {e}"))?;
                        write_frame(&mut self.stdin, &win)
                            .map_err(|e| format!("write window: {e}"))?;
                        unacked = 0;
                    }
                }
                FrameType::Err => {
                    let err: Value = serde_json::from_slice(&frame.payload)
                        .map_err(|e| format!("decode stream err: {e}"))?;
                    return Ok(TimedStreamResult {
                        header,
                        bytes,
                        error: Some(err),
                    });
                }
                other => return Err(format!("unexpected stream frame {other:?}")),
            }
        }
    }

    fn send_req(
        &mut self,
        op: &str,
        account: Option<&AccountContext>,
        params: &Value,
        deadline_ms: u64,
    ) -> Result<u32, String> {
        let sid = self.next_sid;
        self.next_sid = self.next_sid.saturating_add(2);
        let mut env = serde_json::Map::new();
        env.insert("op".to_owned(), Value::String(op.to_owned()));
        env.insert("deadline_ms".to_owned(), Value::from(deadline_ms));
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
        Ok(sid)
    }
}

impl Drop for PluginHarness {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(h) = self.stderr_thread.take() {
            let _ = h.join();
        }
    }
}
