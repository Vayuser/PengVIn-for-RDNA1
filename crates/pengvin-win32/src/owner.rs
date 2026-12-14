use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Slice {
    N02,
    N03,
    N04,
    N05,
    N06,
    N07,
    N08,
}

impl fmt::Display for Slice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

const FAMILIES: &[(&str, Slice)] = &[
    ("core-memory", Slice::N03),
    ("core-heap", Slice::N03),
    ("core-synch", Slice::N04),
    ("core-processthreads", Slice::N04),
    ("core-processtopology", Slice::N04),
    ("core-threadpool", Slice::N04),
    ("core-fibers", Slice::N04),
    ("core-interlocked", Slice::N04),
    ("core-profile", Slice::N04),
    ("core-realtime", Slice::N04),
    ("core-sysinfo", Slice::N04),
    ("core-datetime", Slice::N04),
    ("core-timezone", Slice::N04),
    ("core-handle", Slice::N04),
    ("core-file", Slice::N05),
    ("core-namedpipe", Slice::N05),
    ("core-console", Slice::N05),
    ("core-io", Slice::N05),
    ("core-libraryloader", Slice::N02),
    ("core-errorhandling", Slice::N02),
    ("core-rtlsupport", Slice::N02),
    ("core-windowserrorreporting", Slice::N02),
    ("rtcore-ntuser", Slice::N06),
    ("core-psm", Slice::N06),
    ("shcore", Slice::N06),
    ("crt", Slice::N08),
];

const DLLS: &[(&str, Slice)] = &[
    ("ucrtbase.dll", Slice::N08),
    ("msvcp_win.dll", Slice::N08),
    ("ws2_32.dll", Slice::N08),
    ("winhttp.dll", Slice::N08),
    ("crypt32.dll", Slice::N08),
    // Loaded by name: libHttpClient and the title look up `RegGetValueW`, the crash handler
    // `MiniDumpWriteDump`.
    ("advapi32.dll", Slice::N08),
    ("bcrypt.dll", Slice::N08),
    ("dbghelp.dll", Slice::N08),
    ("xaudio2_9.dll", Slice::N07),
    ("mfplat.dll", Slice::N07),
    ("mfreadwrite.dll", Slice::N07),
    ("avrt.dll", Slice::N07),
    ("mmdevapi.dll", Slice::N07),
    // Imported by AMD's FidelityFX DLLs; claimed, `LoadLibrary("vulkan-1.dll")` also gets a handle.
    ("vulkan-1.dll", Slice::N08),
    // AMD's frame generation imports it; a function N06 does not answer is refused by name, not N08's.
    ("user32.dll", Slice::N06),
];

const MIXED: &[&str] = &["kernel32.dll", "kernelbase.dll", "ntdll.dll"];

pub fn owner(dll: &str, function: &str) -> Slice {
    let dll = dll.to_ascii_lowercase();
    if MIXED.contains(&dll.as_str()) {
        return by_name(function);
    }
    if let Some(&(_, slice)) = DLLS.iter().find(|(pattern, _)| matches(pattern, &dll)) {
        return slice;
    }
    let family = dll
        .strip_prefix("api-ms-win-")
        .or_else(|| dll.strip_prefix("ext-ms-win-"));
    if let Some(family) = family
        && let Some(&(_, slice)) = FAMILIES.iter().find(|(name, _)| in_family(family, name))
    {
        return slice;
    }
    Slice::N08
}

pub fn claims(dll: &str) -> bool {
    let dll = dll.to_ascii_lowercase();
    MIXED.contains(&dll.as_str())
        || DLLS.iter().any(|(pattern, _)| matches(pattern, &dll))
        || dll
            .strip_prefix("api-ms-win-")
            .or_else(|| dll.strip_prefix("ext-ms-win-"))
            .is_some_and(|family| FAMILIES.iter().any(|(name, _)| in_family(family, name)))
}

fn matches(pattern: &str, dll: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => dll.starts_with(prefix),
        None => dll == pattern,
    }
}

fn in_family(family: &str, name: &str) -> bool {
    family
        .strip_prefix(name)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
}

const NAME_RULES: &[(&[&str], &[&str], Slice)] = &[
    (
        &[
            "LoadLibrary",
            "GetProcAddress",
            "GetModule",
            "FreeLibrary",
            "DisableThreadLibraryCalls",
            "Rtl",
            "AddVectored",
            "RemoveVectored",
            "SetUnhandledExceptionFilter",
            "UnhandledExceptionFilter",
            "RaiseException",
            "GetLastError",
            "SetLastError",
            "Wer",
        ],
        &[],
        Slice::N02,
    ),
    (
        &[
            "Virtual",
            "Heap",
            "GetProcessHeap",
            "LocalAlloc",
            "LocalReAlloc",
            "LocalFree",
            "GlobalAlloc",
            "GlobalReAlloc",
            "GlobalFree",
            "MapViewOfFile",
            "UnmapViewOfFile",
            "FlushViewOfFile",
            "OpenFileMapping",
            "CreateFileMapping",
        ],
        &["WriteWatch", "MemoryStatus"],
        Slice::N03,
    ),
    (&["GetFileTime", "SetFileTime"], &[], Slice::N05),
    (
        &[
            "QueryPerformance",
            "GetTickCount",
            "Sleep",
            "SwitchToThread",
        ],
        &["Time"],
        Slice::N04,
    ),
    (
        &[],
        &[
            "File",
            "Directory",
            "Drive",
            "Disk",
            "Volume",
            "Path",
            "IoControl",
            "Overlapped",
            "CompletionPort",
            "QueuedCompletion",
            "Console",
            "Pipe",
            "StdHandle",
        ],
        Slice::N05,
    ),
    (
        &[
            "Wait",
            "Interlocked",
            "Tls",
            "Fls",
            "Fiber",
            "ConvertThreadToFiber",
            "CloseHandle",
            "DuplicateHandle",
            "GetCurrentProcess",
            "GetCurrentThread",
            "ExitThread",
            "ExitProcess",
            "TerminateThread",
            "ResumeThread",
            "SuspendThread",
            "QueueUserAPC",
            "CallbackMayRunLong",
            "GetStartupInfo",
        ],
        &[
            "Thread",
            "Process",
            "Event",
            "Mutex",
            "Semaphore",
            "CriticalSection",
            "SRW",
            "ConditionVariable",
            "InitOnce",
            "SList",
            "Timer",
            "Affinity",
            "Processor",
            "Priority",
        ],
        Slice::N04,
    ),
];

fn by_name(function: &str) -> Slice {
    NAME_RULES
        .iter()
        .find(|(prefixes, contains, _)| {
            prefixes.iter().any(|p| function.starts_with(p))
                || contains.iter().any(|c| function.contains(c))
        })
        .map_or(Slice::N08, |&(_, _, slice)| slice)
}
