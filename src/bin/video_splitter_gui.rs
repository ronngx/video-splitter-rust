#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod gui {
    use std::ffi::c_void;
    use std::fs;
    use std::path::PathBuf;
    use std::ptr::{null, null_mut};
    use std::sync::mpsc::{self, Receiver, TryRecvError};
    use std::thread;

    use video_splitter_rust::{
        run_task_with_log_callback, RawConfig, TaskError, TaskReport,
    };

    type HWND = *mut c_void;
    type HINSTANCE = *mut c_void;
    type HMENU = *mut c_void;
    type WPARAM = usize;
    type LPARAM = isize;
    type LRESULT = isize;

    const WS_CHILD: u32 = 0x4000_0000;
    const WS_VISIBLE: u32 = 0x1000_0000;
    const WS_TABSTOP: u32 = 0x0001_0000;
    const WS_VSCROLL: u32 = 0x0020_0000;
    const WS_CAPTION: u32 = 0x00C0_0000;
    const WS_SYSMENU: u32 = 0x0008_0000;
    const WS_MINIMIZEBOX: u32 = 0x0002_0000;
    const WS_CLIPCHILDREN: u32 = 0x0200_0000;
    const WS_EX_CLIENTEDGE: u32 = 0x0000_0200;

    const ES_AUTOHSCROLL: u32 = 0x0080;
    const ES_AUTOVSCROLL: u32 = 0x0040;
    const ES_MULTILINE: u32 = 0x0004;
    const ES_READONLY: u32 = 0x0800;

    const BS_DEFPUSHBUTTON: u32 = 0x0001;

    const WM_DESTROY: u32 = 0x0002;
    const WM_CLOSE: u32 = 0x0010;
    const WM_SETFONT: u32 = 0x0030;
    const WM_NCCREATE: u32 = 0x0081;
    const WM_NCDESTROY: u32 = 0x0082;
    const WM_COMMAND: u32 = 0x0111;
    const WM_TIMER: u32 = 0x0113;
    const EM_SETSEL: u32 = 0x00B1;
    const EM_SCROLLCARET: u32 = 0x00B7;

    const GWLP_USERDATA: i32 = -21;
    const COLOR_BTNFACE: i32 = 15;
    const IDC_ARROW: usize = 32512;
    const DEFAULT_GUI_FONT: i32 = 17;
    const SW_SHOW: i32 = 5;
    const MB_OK: u32 = 0x0000;
    const MB_ICONINFORMATION: u32 = 0x0040;
    const BIF_RETURNONLYFSDIRS: u32 = 0x0001;
    const BIF_EDITBOX: u32 = 0x0010;
    const BIF_NEWDIALOGSTYLE: u32 = 0x0040;
    const TIMER_ID: usize = 1;

    const ID_EDIT_DIR: i32 = 101;
    const ID_BTN_BROWSE: i32 = 102;
    const ID_EDIT_TARGET: i32 = 103;
    const ID_EDIT_FFMPEG: i32 = 104;
    const ID_EDIT_FFPROBE: i32 = 105;
    const ID_BTN_START: i32 = 106;
    const ID_STATIC_STATUS: i32 = 107;
    const ID_EDIT_LOG: i32 = 108;

    #[repr(C)]
    struct WNDCLASSEXW {
        cb_size: u32,
        style: u32,
        lpfn_wnd_proc: Option<
            unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
        >,
        cb_cls_extra: i32,
        cb_wnd_extra: i32,
        h_instance: HINSTANCE,
        h_icon: *mut c_void,
        h_cursor: *mut c_void,
        h_br_background: *mut c_void,
        lpsz_menu_name: *const u16,
        lpsz_class_name: *const u16,
        h_icon_sm: *mut c_void,
    }

    #[repr(C)]
    struct MSG {
        hwnd: HWND,
        message: u32,
        w_param: WPARAM,
        l_param: LPARAM,
        time: u32,
        pt_x: i32,
        pt_y: i32,
    }

    #[repr(C)]
    struct RECT {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    struct CREATESTRUCTW {
        lp_create_params: *mut c_void,
        h_instance: HINSTANCE,
        h_menu: HMENU,
        hwnd_parent: HWND,
        cy: i32,
        cx: i32,
        y: i32,
        x: i32,
        style: i32,
        lpsz_name: *const u16,
        lpsz_class: *const u16,
        dw_ex_style: u32,
    }

    #[repr(C)]
    struct BROWSEINFOW {
        hwnd_owner: HWND,
        pidl_root: *const c_void,
        psz_display_name: *mut u16,
        lpsz_title: *const u16,
        ul_flags: u32,
        lpfn: Option<unsafe extern "system" fn(HWND, u32, LPARAM, LPARAM) -> i32>,
        l_param: LPARAM,
        i_image: i32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleW(module_name: *const u16) -> HINSTANCE;
    }

    #[link(name = "user32")]
    extern "system" {
        fn RegisterClassExW(class: *const WNDCLASSEXW) -> u16;
        fn CreateWindowExW(
            ex_style: u32,
            class_name: *const u16,
            window_name: *const u16,
            style: u32,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            parent: HWND,
            menu: HMENU,
            instance: HINSTANCE,
            param: *mut c_void,
        ) -> HWND;
        fn DefWindowProcW(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT;
        fn ShowWindow(hwnd: HWND, cmd_show: i32) -> i32;
        fn UpdateWindow(hwnd: HWND) -> i32;
        fn GetMessageW(msg: *mut MSG, hwnd: HWND, filter_min: u32, filter_max: u32) -> i32;
        fn TranslateMessage(msg: *const MSG) -> i32;
        fn DispatchMessageW(msg: *const MSG) -> LRESULT;
        fn PostQuitMessage(exit_code: i32);
        fn DestroyWindow(hwnd: HWND) -> i32;
        fn SetWindowLongPtrW(hwnd: HWND, index: i32, value: isize) -> isize;
        fn GetWindowLongPtrW(hwnd: HWND, index: i32) -> isize;
        fn SendMessageW(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT;
        fn SetWindowTextW(hwnd: HWND, text: *const u16) -> i32;
        fn GetWindowTextW(hwnd: HWND, buffer: *mut u16, max_count: i32) -> i32;
        fn GetWindowTextLengthW(hwnd: HWND) -> i32;
        fn EnableWindow(hwnd: HWND, enable: i32) -> i32;
        fn SetTimer(
            hwnd: HWND,
            id: usize,
            elapse: u32,
            timer_func: Option<unsafe extern "system" fn(HWND, u32, usize, u32)>,
        ) -> usize;
        fn KillTimer(hwnd: HWND, id: usize) -> i32;
        fn MessageBoxW(hwnd: HWND, text: *const u16, caption: *const u16, flags: u32) -> i32;
        fn LoadCursorW(instance: HINSTANCE, cursor_name: *const u16) -> *mut c_void;
        fn AdjustWindowRectEx(rect: *mut RECT, style: u32, menu: i32, ex_style: u32) -> i32;
        fn SetProcessDPIAware() -> i32;
    }

    #[link(name = "gdi32")]
    extern "system" {
        fn GetStockObject(index: i32) -> *mut c_void;
    }

    #[link(name = "shell32")]
    extern "system" {
        fn SHBrowseForFolderW(info: *mut BROWSEINFOW) -> *mut c_void;
        fn SHGetPathFromIDListW(pidl: *const c_void, path: *mut u16) -> i32;
    }

    #[link(name = "ole32")]
    extern "system" {
        fn CoInitializeEx(reserved: *mut c_void, coinit: u32) -> i32;
        fn CoUninitialize();
        fn CoTaskMemFree(ptr: *mut c_void);
    }

    enum WorkerMsg {
        Log(String),
        Done(Result<TaskReport, TaskError>),
    }

    struct AppState {
        dir_edit: HWND,
        target_edit: HWND,
        ffmpeg_edit: HWND,
        ffprobe_edit: HWND,
        start_btn: HWND,
        status_label: HWND,
        log_edit: HWND,
        receiver: Option<Receiver<WorkerMsg>>,
        running: bool,
        log_text: String,
    }

    impl AppState {
        fn new() -> Self {
            Self {
                dir_edit: null_mut(),
                target_edit: null_mut(),
                ffmpeg_edit: null_mut(),
                ffprobe_edit: null_mut(),
                start_btn: null_mut(),
                status_label: null_mut(),
                log_edit: null_mut(),
                receiver: None,
                running: false,
                log_text: String::from(
                    "就绪。请选择输入目录并设置目标分片大小（MiB），然后点击“开始任务”。\n",
                ),
            }
        }
    }

    fn to_wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn normalize_crlf(text: &str) -> String {
        text.replace("\r\n", "\n").replace('\n', "\r\n")
    }

    unsafe fn set_text(hwnd: HWND, text: &str) {
        let normalized = normalize_crlf(text);
        let wide = to_wide(&normalized);
        SetWindowTextW(hwnd, wide.as_ptr());
    }

    unsafe fn get_text(hwnd: HWND) -> String {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let copied = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        if copied <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..copied as usize])
    }

    unsafe fn add_control(
        parent: HWND,
        class_name: &str,
        text: &str,
        style: u32,
        ex_style: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        id: i32,
        font: *mut c_void,
    ) -> HWND {
        let class_wide = to_wide(class_name);
        let text_wide = to_wide(text);
        let hwnd = CreateWindowExW(
            ex_style,
            class_wide.as_ptr(),
            text_wide.as_ptr(),
            WS_CHILD | WS_VISIBLE | style,
            x,
            y,
            width,
            height,
            parent,
            id as usize as HMENU,
            GetModuleHandleW(null()),
            null_mut(),
        );
        if !hwnd.is_null() && !font.is_null() {
            SendMessageW(hwnd, WM_SETFONT, font as usize, 1);
        }
        hwnd
    }

    unsafe fn create_controls(hwnd: HWND, state: &mut AppState) {
        let font = GetStockObject(DEFAULT_GUI_FONT);
        let edit_style = WS_TABSTOP | ES_AUTOHSCROLL;

        add_control(
            hwnd,
            "STATIC",
            "输入目录:",
            0,
            0,
            16,
            18,
            90,
            22,
            0,
            font,
        );
        state.dir_edit = add_control(
            hwnd,
            "EDIT",
            "",
            edit_style,
            WS_EX_CLIENTEDGE,
            112,
            16,
            570,
            24,
            ID_EDIT_DIR,
            font,
        );
        add_control(
            hwnd,
            "BUTTON",
            "浏览...",
            WS_TABSTOP,
            0,
            694,
            15,
            90,
            26,
            ID_BTN_BROWSE,
            font,
        );

        add_control(
            hwnd,
            "STATIC",
            "目标分片大小 (MiB):",
            0,
            0,
            16,
            54,
            160,
            22,
            0,
            font,
        );
        state.target_edit = add_control(
            hwnd,
            "EDIT",
            "100",
            edit_style,
            WS_EX_CLIENTEDGE,
            184,
            52,
            100,
            24,
            ID_EDIT_TARGET,
            font,
        );
        add_control(
            hwnd,
            "STATIC",
            "允许范围 1 - 4096 的整数，默认 100（1 MiB = 1024 × 1024 字节）",
            0,
            0,
            296,
            54,
            480,
            22,
            0,
            font,
        );

        add_control(
            hwnd,
            "STATIC",
            "FFmpeg 路径 (可选):",
            0,
            0,
            16,
            90,
            160,
            22,
            0,
            font,
        );
        state.ffmpeg_edit = add_control(
            hwnd,
            "EDIT",
            "",
            edit_style,
            WS_EX_CLIENTEDGE,
            184,
            88,
            600,
            24,
            ID_EDIT_FFMPEG,
            font,
        );

        add_control(
            hwnd,
            "STATIC",
            "FFprobe 路径 (可选):",
            0,
            0,
            16,
            126,
            160,
            22,
            0,
            font,
        );
        state.ffprobe_edit = add_control(
            hwnd,
            "EDIT",
            "",
            edit_style,
            WS_EX_CLIENTEDGE,
            184,
            124,
            600,
            24,
            ID_EDIT_FFPROBE,
            font,
        );

        state.start_btn = add_control(
            hwnd,
            "BUTTON",
            "开始任务",
            WS_TABSTOP | BS_DEFPUSHBUTTON,
            0,
            184,
            160,
            130,
            32,
            ID_BTN_START,
            font,
        );
        state.status_label = add_control(
            hwnd,
            "STATIC",
            "就绪",
            0,
            0,
            330,
            168,
            454,
            24,
            ID_STATIC_STATUS,
            font,
        );

        state.log_edit = add_control(
            hwnd,
            "EDIT",
            "",
            WS_TABSTOP
                | WS_VSCROLL
                | ES_MULTILINE
                | ES_AUTOVSCROLL
                | ES_READONLY,
            WS_EX_CLIENTEDGE,
            16,
            208,
            768,
            410,
            ID_EDIT_LOG,
            font,
        );
    }

    fn default_log_dir() -> PathBuf {
        if let Some(profile) = std::env::var_os("USERPROFILE") {
            PathBuf::from(profile).join("video-splitter-logs")
        } else {
            std::env::temp_dir().join("video-splitter-logs")
        }
    }

    unsafe fn scroll_log_to_end(log_edit: HWND) {
        SendMessageW(log_edit, EM_SETSEL, usize::MAX, -1);
        SendMessageW(log_edit, EM_SCROLLCARET, 0, 0);
    }

    unsafe fn update_log_view(state: &mut AppState) {
        set_text(state.log_edit, &state.log_text);
        scroll_log_to_end(state.log_edit);
    }

    unsafe fn browse_folder(hwnd: HWND, state: &mut AppState) {
        let title = to_wide("选择待处理视频目录");
        let mut display = [0u16; 260];
        let mut info = BROWSEINFOW {
            hwnd_owner: hwnd,
            pidl_root: null(),
            psz_display_name: display.as_mut_ptr(),
            lpsz_title: title.as_ptr(),
            ul_flags: BIF_RETURNONLYFSDIRS | BIF_EDITBOX | BIF_NEWDIALOGSTYLE,
            lpfn: None,
            l_param: 0,
            i_image: 0,
        };
        let pidl = SHBrowseForFolderW(&mut info);
        if pidl.is_null() {
            return;
        }
        let mut path = [0u16; 260];
        if SHGetPathFromIDListW(pidl, path.as_mut_ptr()) != 0 {
            let len = path.iter().position(|&c| c == 0).unwrap_or(path.len());
            let selected = String::from_utf16_lossy(&path[..len]);
            set_text(state.dir_edit, &selected);
        }
        CoTaskMemFree(pidl);
    }

    fn last_log_message(chunk: &str) -> Option<String> {
        let line = chunk.lines().rev().find(|l| !l.trim().is_empty())?;
        let parts: Vec<&str> = line.splitn(4, "] ").collect();
        let message = if parts.len() == 4 { parts[3] } else { line };
        let short: String = message.chars().take(72).collect();
        Some(short)
    }

    fn format_summary(report: &TaskReport) -> String {
        let mut s = String::new();
        s.push_str("\n========== 任务汇总 ==========\n");
        s.push_str(&format!("任务 ID: {}\n", report.task_id));
        s.push_str(&format!("日志文件: {}\n", report.log_file.display()));
        s.push_str(&format!("输入目录: {}\n", report.input_dir.display()));
        s.push_str(&format!(
            "目标分片大小: {} MiB ({} 字节)\n",
            report.target_mib, report.target_bytes
        ));
        s.push_str(&format!("扫描到的视频文件数量: {}\n", report.discovered));
        s.push_str(&format!("跳过文件数量: {}\n", report.skipped));
        s.push_str(&format!("成功处理的源文件数量: {}\n", report.succeeded));
        s.push_str(&format!("失败文件数量: {}\n", report.failed));
        s.push_str(&format!("生成的最终分片数量: {}\n", report.outputs.len()));
        for out in &report.outputs {
            let size = fs::metadata(out).map(|m| m.len()).unwrap_or(0);
            s.push_str(&format!("  {} ({} 字节)\n", out.display(), size));
        }
        if !report.failures.is_empty() {
            s.push_str("失败文件列表:\n");
            for f in &report.failures {
                s.push_str(&format!(
                    "  {} [{}]: {}\n",
                    f.source.display(),
                    f.kind.label(),
                    f.reason
                ));
            }
        }
        s
    }

    unsafe fn poll_worker(state: &mut AppState) {
        let mut logs: Vec<String> = Vec::new();
        let mut done: Option<Result<TaskReport, TaskError>> = None;

        if let Some(rx) = state.receiver.as_ref() {
            loop {
                match rx.try_recv() {
                    Ok(WorkerMsg::Log(chunk)) => logs.push(chunk),
                    Ok(WorkerMsg::Done(result)) => {
                        done = Some(result);
                        break;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        done = Some(Err(TaskError::Io(
                            "任务线程意外终止，请查看日志目录".to_string(),
                        )));
                        break;
                    }
                }
            }
        }

        let mut latest: Option<String> = None;
        if !logs.is_empty() {
            for chunk in logs {
                if let Some(msg) = last_log_message(&chunk) {
                    latest = Some(msg);
                }
                state.log_text.push_str(&chunk);
            }
            update_log_view(state);
            if let Some(msg) = latest {
                set_text(state.status_label, &format!("处理中: {}", msg));
            }
        }

        if let Some(result) = done {
            state.receiver = None;
            state.running = false;
            EnableWindow(state.start_btn, 1);
            match result {
                Ok(report) => {
                    let summary = format_summary(&report);
                    state.log_text.push_str(&summary);
                    update_log_view(state);
                    let status = format!(
                        "任务完成：发现 {}，跳过 {}，成功 {}，失败 {}，分片 {}",
                        report.discovered,
                        report.skipped,
                        report.succeeded,
                        report.failed,
                        report.outputs.len()
                    );
                    set_text(state.status_label, &status);
                }
                Err(e) => {
                    state.log_text.push_str(&format!("\n任务失败: {}\n", e));
                    update_log_view(state);
                    set_text(state.status_label, "任务失败，请查看下方日志");
                }
            }
        }
    }

    unsafe fn start_task(hwnd: HWND, state: &mut AppState) {
        if state.running {
            return;
        }
        let input_dir = get_text(state.dir_edit).trim().to_string();
        let target_text = get_text(state.target_edit).trim().to_string();
        let target_mib = match target_text.parse::<u64>() {
            Ok(v) => v,
            Err(_) => {
                let msg = "目标分片大小必须是 1 - 4096 之间的整数 (MiB)";
                state.log_text = format!("输入错误: {}\n", msg);
                update_log_view(state);
                set_text(state.status_label, msg);
                return;
            }
        };
        let ffmpeg_text = get_text(state.ffmpeg_edit).trim().to_string();
        let ffprobe_text = get_text(state.ffprobe_edit).trim().to_string();

        let raw = RawConfig {
            input_dir: PathBuf::from(input_dir),
            target_mib,
            ffmpeg: if ffmpeg_text.is_empty() {
                None
            } else {
                Some(PathBuf::from(ffmpeg_text))
            },
            ffprobe: if ffprobe_text.is_empty() {
                None
            } else {
                Some(PathBuf::from(ffprobe_text))
            },
            log_dir: Some(default_log_dir()),
        };

        let (tx, rx) = mpsc::channel::<WorkerMsg>();
        let callback_tx = tx.clone();
        let spawned = thread::Builder::new()
            .name("video-splitter-worker".to_string())
            .spawn(move || {
                let callback = move |chunk: &str| {
                    let _ = callback_tx.send(WorkerMsg::Log(chunk.to_string()));
                };
                let result = run_task_with_log_callback(raw, callback);
                let _ = tx.send(WorkerMsg::Done(result));
            });

        match spawned {
            Ok(_) => {
                state.running = true;
                state.receiver = Some(rx);
                state.log_text = String::from("正在启动任务...\n");
                update_log_view(state);
                set_text(state.status_label, "任务运行中，请稍候...");
                EnableWindow(state.start_btn, 0);
                let _ = hwnd;
            }
            Err(e) => {
                let msg = format!("无法启动任务线程: {}", e);
                state.log_text = format!("错误: {}\n", msg);
                update_log_view(state);
                set_text(state.status_label, &msg);
            }
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_NCCREATE {
            let create = lparam as *const CREATESTRUCTW;
            if !create.is_null() {
                let ptr = (*create).lp_create_params;
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
            }
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }

        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppState;
        if msg == WM_NCDESTROY {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let result = DefWindowProcW(hwnd, msg, wparam, lparam);
            if !ptr.is_null() {
                drop(Box::from_raw(ptr));
            }
            return result;
        }
        if ptr.is_null() {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let state = &mut *ptr;

        match msg {
            WM_COMMAND => {
                let id = (wparam & 0xFFFF) as i32;
                let code = ((wparam >> 16) & 0xFFFF) as u32;
                if code == 0 {
                    match id {
                        ID_BTN_BROWSE => browse_folder(hwnd, state),
                        ID_BTN_START => start_task(hwnd, state),
                        _ => {}
                    }
                }
                0
            }
            WM_TIMER => {
                if wparam == TIMER_ID {
                    poll_worker(state);
                }
                0
            }
            WM_CLOSE => {
                if state.running {
                    let text = to_wide("任务正在运行，请等待任务完成后再关闭窗口。");
                    let caption = to_wide("视频分片工具");
                    MessageBoxW(
                        hwnd,
                        text.as_ptr(),
                        caption.as_ptr(),
                        MB_OK | MB_ICONINFORMATION,
                    );
                    0
                } else {
                    DestroyWindow(hwnd);
                    0
                }
            }
            WM_DESTROY => {
                KillTimer(hwnd, TIMER_ID);
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    pub fn run() {
        unsafe {
            let _ = SetProcessDPIAware();
            let coinit = CoInitializeEx(null_mut(), 0x2);
            let instance = GetModuleHandleW(null());
            let class_name = to_wide("VideoSplitterRustGuiWindowClass");
            let window_title = to_wide("视频分片工具");

            let wc = WNDCLASSEXW {
                cb_size: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: 0,
                lpfn_wnd_proc: Some(wnd_proc),
                cb_cls_extra: 0,
                cb_wnd_extra: 0,
                h_instance: instance,
                h_icon: null_mut(),
                h_cursor: LoadCursorW(null_mut(), IDC_ARROW as *const u16),
                h_br_background: (COLOR_BTNFACE + 1) as usize as *mut c_void,
                lpsz_menu_name: null(),
                lpsz_class_name: class_name.as_ptr(),
                h_icon_sm: null_mut(),
            };
            if RegisterClassExW(&wc) == 0 {
                return;
            }

            let style = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: 800,
                bottom: 634,
            };
            AdjustWindowRectEx(&mut rect, style, 0, 0);

            let state_ptr = Box::into_raw(Box::new(AppState::new()));
            let hwnd = CreateWindowExW(
                0,
                class_name.as_ptr(),
                window_title.as_ptr(),
                style,
                0x8000_0000u32 as i32,
                0x8000_0000u32 as i32,
                rect.right - rect.left,
                rect.bottom - rect.top,
                null_mut(),
                null_mut(),
                instance,
                state_ptr as *mut c_void,
            );
            if hwnd.is_null() {
                drop(Box::from_raw(state_ptr));
                return;
            }

            create_controls(hwnd, &mut *state_ptr);
            update_log_view(&mut *state_ptr);
            SetTimer(hwnd, TIMER_ID, 100, None);
            ShowWindow(hwnd, SW_SHOW);
            UpdateWindow(hwnd);

            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if coinit >= 0 {
                CoUninitialize();
            }
        }
    }
}

fn main() {
    #[cfg(windows)]
    {
        gui::run();
    }
    #[cfg(not(windows))]
    {
        eprintln!("video-splitter-gui 仅支持 Windows 平台；非 Windows 平台请使用命令行 video-splitter。");
    }
}
