pub mod maafw_ffi;
pub mod pipe_client;
pub mod plugin;
pub mod protocol;
pub mod receiver;
pub mod shm;

pub use plugin::{
    GetApiVersion, GetPluginVersion, OnContextEvent, OnControllerEvent, OnPluginFlush,
    OnPluginInit, OnPluginShutdown, OnResourceEvent, OnTaskerEvent,
};
pub use protocol::{
    DEFAULT_PIPE_NAME, DEFAULT_SHM_NAME, ENV_FRAME_ROI, ENV_PIPE_NAME, ENV_PLUGIN_LOG,
    ENV_SHM_NAME, FrameRoi, MaaActionDetail, MaaFrameRef, MaaPluginEvent, MaaRecognitionDetail,
};
pub use receiver::MaaPipeReceiver;
pub use shm::{ShmFrame, ShmFrameReader, ShmFrameWriter};

#[cfg(test)]
mod tests {
    use std::ffi::CStr;
    use std::ptr;
    use std::time::{Duration, Instant};

    use super::*;
    use crate::pipe_client::NonBlockingPipeClient;

    #[test]
    fn plugin_exports_abi_version_1() {
        assert_eq!(GetApiVersion(), 1);
        let ver = unsafe { CStr::from_ptr(GetPluginVersion()) }
            .to_str()
            .expect("valid utf8");
        assert!(ver.contains("dmc"));
    }

    #[test]
    fn disconnected_client_never_blocks_host() {
        let pipe = format!(r"\\.\pipe\dmc-maa-missing-{}", std::process::id());
        let client = NonBlockingPipeClient::start(pipe, None);
        let t0 = Instant::now();
        for i in 0..10_000u32 {
            assert!(!client.try_send(format!("{{\"i\":{i}}}")));
        }
        let elapsed = t0.elapsed();
        assert!(
            elapsed < Duration::from_millis(100),
            "10k sends with no listener took {:?}",
            elapsed
        );
        assert_eq!(client.dropped_total(), 10_000);
        client.shutdown();
    }

    #[test]
    fn pipe_roundtrip_and_nonblocking_backpressure() {
        let pid = std::process::id();
        let pipe = format!(r"\\.\pipe\dmc-maa-test-pipe-{pid}");
        let shm = format!(r"Local\dmc-maa-test-pipe-shm-{pid}");

        let mut server = MaaPipeReceiver::start(&pipe, &shm).expect("start server");
        let client = NonBlockingPipeClient::start(pipe, None);

        // Wait up to 1s for background thread to connect
        let deadline = Instant::now() + Duration::from_secs(1);
        while !client.is_connected() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(client.is_connected(), "client failed to connect to pipe server");

        let ev = MaaPluginEvent {
            seq: 1,
            timestamp_ms: 123456,
            pid,
            scope: "context".to_string(),
            message: "Node.Recognition.Succeeded".to_string(),
            details: serde_json::json!({"reco_id": 42, "name": "TestNode"}),
            recognition: None,
            action: None,
            frame: None,
            callback_us: 12,
            dropped_total: 0,
        };
        let line = serde_json::to_string(&ev).unwrap();
        assert!(client.try_send(line));

        let received = server
            .receiver()
            .recv_timeout(Duration::from_secs(2))
            .expect("should receive MaaPluginEvent over Named Pipe");
        assert_eq!(received.message, "Node.Recognition.Succeeded");
        assert_eq!(received.details["reco_id"], 42);

        client.shutdown();
        server.stop();
    }

    #[test]
    fn host_callbacks_with_null_handles_and_no_listener_are_instant() {
        // Ensures exported C callbacks never crash or stall even without MaaFramework.dll loaded.
        let msg = c"Node.Recognition.Succeeded";
        let details = c"{\"reco_id\":100}";
        let t0 = Instant::now();
        for _ in 0..1000 {
            OnContextEvent(ptr::null_mut(), msg.as_ptr(), details.as_ptr(), ptr::null_mut());
        }
        assert!(t0.elapsed() < Duration::from_millis(100));
    }

    #[test]
    fn stalled_pipe_consumer_never_blocks_host_callbacks() {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::Storage::FileSystem::PIPE_ACCESS_INBOUND;
        use windows::Win32::System::Pipes::{
            ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE, PIPE_WAIT,
        };
        use windows::core::PCWSTR;

        let pid = std::process::id();
        let pipe_name = format!(r"\\.\pipe\dmc-maa-hung-{pid}");
        let wide: Vec<u16> = OsStr::new(&pipe_name)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        // Create a tiny 4KB pipe server that accepts the connection and NEVER reads a single byte.
        let server_pipe = unsafe {
            CreateNamedPipeW(
                PCWSTR(wide.as_ptr()),
                PIPE_ACCESS_INBOUND,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                1,
                4096,
                4096,
                0,
                None,
            )
        };
        assert!(!server_pipe.is_invalid());
        let pipe_raw = server_pipe.0 as usize;
        let accept_thread = std::thread::spawn(move || {
            let h = windows::Win32::Foundation::HANDLE(pipe_raw as *mut std::ffi::c_void);
            let _ = unsafe { ConnectNamedPipe(h, None) };
            // Intentionally hang without reading!
            std::thread::sleep(Duration::from_millis(600));
            let _ = unsafe { CloseHandle(h) };
        });

        let client = NonBlockingPipeClient::start(pipe_name, None);
        let deadline = Instant::now() + Duration::from_secs(1);
        while !client.is_connected() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(client.is_connected());

        // Flood with 2,000 large 8KB payloads (>16 MB, far exceeding the 4KB pipe buffer).
        // Host callback path `try_send` MUST remain strictly non-blocking.
        let big = "x".repeat(8192);
        let t0 = Instant::now();
        for _ in 0..2000 {
            let _ = client.try_send(big.clone());
        }
        let elapsed = t0.elapsed();
        assert!(
            elapsed < Duration::from_millis(100),
            "try_send blocked under stalled consumer: {:?}",
            elapsed
        );
        assert!(client.dropped_total() > 0);

        // Background writer should trip the 50ms overlapped write timeout and drop the stalled connection.
        let drop_deadline = Instant::now() + Duration::from_secs(2);
        while client.is_connected() && Instant::now() < drop_deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !client.is_connected(),
            "writer should disconnect stalled consumer after timeout"
        );

        client.shutdown();
        let _ = accept_thread.join();
    }
}
