use std::fmt::Write;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Id(&'static str),
    At,
    Raw,
    Took,
    Nanos,
    Ticks,
    Bytes,
    Count,
    Hash,
    Handle,
    Number,
    Enum(&'static [&'static str]),
}

impl Kind {
    pub fn code(self) -> u8 {
        match self {
            Self::Id(_) => b'i',
            Self::At => b'a',
            Self::Raw => b'r',
            Self::Took => b't',
            Self::Nanos => b'N',
            Self::Ticks => b'g',
            Self::Bytes => b'b',
            Self::Count => b'c',
            Self::Hash => b'h',
            Self::Handle => b'p',
            Self::Number => b'n',
            Self::Enum(_) => b'e',
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Field {
    pub name: &'static str,
    pub kind: Kind,
}

#[derive(Clone, Copy, Debug)]
pub enum Source {
    Probe,
    Driver,
    Recorder,
}

#[derive(Clone, Copy, Debug)]
pub struct Fact {
    pub code: u16,
    pub table: &'static str,
    pub about: &'static str,
    pub entity: bool,
    pub named: bool,
    pub source: Source,
    pub fields: &'static [Field],
    pub list: Option<Field>,
}

pub trait Value {
    fn value(self) -> u64;
}

macro_rules! plain {
    ($($t:ty),*) => {
        $(impl Value for $t {
            #[inline(always)]
            fn value(self) -> u64 {
                self as u64
            }
        })*
    };
}

plain!(u64, u32, u16, u8, usize, i64, i32, bool);

macro_rules! names {
    ($( $name:ident { $( $variant:ident = $text:literal ),* $(,)? } )*) => {
        $(
            #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
            #[repr(u8)]
            pub enum $name {
                $( $variant ),*
            }

            impl $name {
                pub const NAMES: &'static [&'static str] = &[$( $text ),*];
                pub const VARIANTS: &'static [&'static str] = &[$( stringify!($variant) ),*];

                pub fn name(self) -> &'static str {
                    Self::NAMES[self as usize]
                }

                pub fn from_value(value: u64) -> Option<Self> {
                    const ALL: &[$name] = &[$( $name::$variant ),*];
                    ALL.get(value as usize).copied()
                }
            }

            impl Value for $name {
                #[inline(always)]
                fn value(self) -> u64 {
                    self as u64
                }
            }
        )*

        pub const ENUMS: &[(&str, &[&str], &[&str])] = &[$( (stringify!($name), $name::NAMES, $name::VARIANTS) ),*];
    };
}

names! {
    Stage {
        Vertex = "vertex",
        Hull = "hull",
        Domain = "domain",
        Geometry = "geometry",
        Pixel = "pixel",
        Mesh = "mesh",
        Amplification = "amplification",
        Compute = "compute",
        RayTracing = "ray tracing",
        Other = "other",
    }
    QueueKind {
        Graphics = "graphics",
        Compute = "compute",
        Copy = "copy",
        Video = "video",
        Present = "present",
    }
    ResourceKind {
        Buffer = "buffer",
        Texture1d = "texture 1d",
        Texture2d = "texture 2d",
        Texture3d = "texture 3d",
        Heap = "heap",
        Structure = "acceleration structure",
        Pool = "page pool",
        Internal = "ours",
    }
    Origin {
        Committed = "committed",
        Placed = "placed",
        Reserved = "reserved",
        TitleMemory = "title memory",
        Runtime = "runtime",
        Driver = "driver",
    }
    Place {
        Disk = "disk",
        Ram = "ram",
        Gtt = "gtt",
        Vram = "vram",
        Nowhere = "nowhere",
    }
    Cause {
        Read = "a file read",
        Decompress = "decompression",
        Upload = "title memory to the card",
        Readback = "the card to title memory",
        Copy = "a copy on the card",
        Clear = "a clear",
        Residency = "texture residency",
        Compaction = "page compaction",
        Evict = "the kernel evicts",
        Restore = "the kernel restores",
        Allocate = "an allocation",
        Zero = "zeroed pages",
        Staging = "staging",
    }
    PipelineKind {
        Graphics = "graphics",
        Compute = "compute",
        RayTracing = "ray tracing",
    }
    Command {
        Draw = "draw",
        DrawIndexed = "draw indexed",
        DrawIndirect = "draw indirect",
        DrawIndexedIndirect = "draw indexed indirect",
        Mesh = "mesh",
        MeshIndirect = "mesh indirect",
        Dispatch = "dispatch",
        DispatchIndirect = "dispatch indirect",
        TraceRays = "trace rays",
        BuildStructure = "build structure",
        CopyStructure = "copy structure",
        CopyBuffer = "copy buffer",
        CopyImage = "copy image",
        CopyBufferImage = "copy buffer to image",
        CopyImageBuffer = "copy image to buffer",
        Fill = "fill",
        Update = "update",
        ClearColor = "clear color",
        ClearDepth = "clear depth",
        ClearAttachments = "clear attachments",
        Resolve = "resolve",
        Blit = "blit",
        Barrier = "barrier",
        Flush = "cache flush",
        Query = "query",
        Timestamp = "timestamp",
        Generated = "generated commands",
        Internal = "the driver's own work",
        Other = "other",
    }
    PageStep {
        Shown = "shown",
        Hidden = "hidden",
        Zeroed = "zeroed",
        Made = "made",
        Freed = "freed",
    }
    Cache {
        Memory = "in memory",
        Disk = "on disk",
        Driver = "in the driver",
        Miss = "compiled",
    }
    PresentStep {
        Asked = "asked by the title",
        Handed = "handed to the window system",
        Unconfirmed = "display unconfirmed",
        Shown = "first pixel confirmed",
        Unseen = "no first pixel reported",
        Late = "display wait timed out",
        Lost = "display feedback lost",
    }
    Counted {
        PixelInvocations = "pixel shader invocations",
        ClippedPrimitives = "primitives out of the clipper",
        ClipperInvocations = "primitives into the clipper",
        VertexInvocations = "vertex shader invocations",
        GeometryInvocations = "geometry shader invocations",
        GeometryPrimitives = "geometry shader primitives",
        InputPrimitives = "input primitives",
        InputVertices = "input vertices",
        HullInvocations = "hull shader invocations",
        DomainInvocations = "domain shader invocations",
        ComputeInvocations = "compute shader invocations",
        MeshInvocations = "mesh shader invocations",
        MeshPrimitives = "mesh shader primitives",
        TaskInvocations = "amplification shader invocations",
        L0Requests = "l0 cache requests",
        L0Misses = "l0 cache misses",
        L2Requests = "l2 cache requests",
        L2Misses = "l2 cache misses",
        Busy = "cycles the command processor was busy",
        PreRasterBusy = "cycles pre-raster waves were in flight",
        PixelBusy = "cycles pixel waves were in flight",
        ComputeBusy = "cycles compute waves were in flight",
        Waves = "waves launched",
        Valu = "vector alu instructions",
        Salu = "scalar alu instructions",
        ValuCycles = "vector alu cycles",
        VmemLoads = "vector loads",
        VmemStores = "vector stores",
        Smem = "scalar memory instructions",
        Lds = "local data share instructions",
        Reads32 = "32 byte reads",
        Reads64 = "64 byte reads",
        Reads128 = "128 byte reads",
        Reads256 = "256 byte reads",
        Writes = "write requests",
        Writes64 = "64 byte writes",
        Waves32 = "wave32 launches",
        Waves64 = "wave64 launches",
        Items = "lanes at launch",
        WaveCycles = "resident wave cycles",
        SqCycles = "shader engine cycles",
        SqBusy = "active shader engine cycles",
        ValuItems = "active vector instruction lanes",
        Reads = "read requests",
        Writes32 = "32 byte writes",
        Writes128 = "128 byte writes",
        Writes256 = "256 byte writes",
    }
    Binding {
        Descriptors = "descriptor tables",
        Buffer = "buffers",
        Unsized = "buffers with no size or past 256 MB, read as 256 MB",
        Root = "root descriptors, read as 4 KB",
        Index = "index buffers",
        Vertex = "vertex buffers",
        Image = "images",
        Target = "render targets",
    }
    Owner {
        Kernel = "the kernel's count for the process",
        TitleCommitted = "the title's committed memory",
        TitlePages = "the title's pages",
        TitleResources = "the title's resources",
        Images = "image blocks",
        Ours = "ours",
        Driver = "the driver's own",
        ImageAllocations = "image allocator: occupied",
        ImageReserve = "image allocator: unused",
    }
    DeepWhy {
        Every = "every so many frames",
        Key = "the key",
        Slow = "the frame before it was slow",
    }
    RouteStep {
        Going = "on the way",
        Arrived = "arrived",
        Left = "left",
    }
    Backing {
        Card = "a card buffer, mapped",
        Shared = "shared memory",
        Anonymous = "anonymous memory",
        Heap = "the process heap",
        Stack = "a stack",
        Code = "code",
        File = "a file",
        Reserved = "reserved, nothing behind it",
        Other = "other",
    }
    Ledger {
        Cpu = "cpu",
        Card = "card",
        Bytes = "bytes",
    }
}

macro_rules! facts {
    ($(
        $code:literal $Name:ident $table:literal $source:ident $entity:literal $named:literal $about:literal
        { $( $field:ident : $ty:ty = $kind:expr ),* $(,)? }
        $( [ $list:ident = $lkind:expr ] )?
    ;)*) => {
        $(
            #[derive(Clone, Copy, Debug)]
            pub struct $Name {
                $( pub $field: $ty ),*
            }

            impl $Name {
                pub const CODE: u16 = $code;
                pub const FIELDS: usize = [$( stringify!($field) ),*].len();

                #[inline(always)]
                pub fn values(self) -> [u64; [$( stringify!($field) ),*].len()] {
                    [$( Value::value(self.$field) ),*]
                }

                #[inline(always)]
                pub fn emit(self) {
                    #[cfg(feature = "profiling")]
                    crate::on::fact($code, self.values());
                }

                #[allow(unused_variables)]
                #[inline(always)]
                pub fn emit_list(self, list: &[u64]) {
                    #[cfg(feature = "profiling")]
                    crate::on::fact_list($code, &self.values(), list);
                }
            }
        )*

        pub const FACTS: &[Fact] = &[$(
            Fact {
                code: $code,
                table: $table,
                about: $about,
                entity: $entity,
                named: $named,
                source: Source::$source,
                fields: &[$( Field { name: stringify!($field), kind: $kind } ),*],
                list: facts!(@list $( $list = $lkind )?),
            }
        ),*];
    };
    (@list) => { None };
    (@list $list:ident = $kind:expr) => { Some(Field { name: stringify!($list), kind: $kind }) };
}

use Kind::{At, Bytes, Count, Handle, Hash, Id, Nanos, Number, Raw, Ticks, Took};

facts! {
    1 Queue "queues" Probe true true "a queue the title hands work to"
        { id: u64 = Id("queues"), kind: QueueKind = Kind::Enum(QueueKind::NAMES), family: u32 = Number, index: u32 = Number };
    2 Shader "shaders" Probe true true "one of the title's programs, by its hash"
        { id: u64 = Id("shaders"), hash: u64 = Hash, stage: Stage = Kind::Enum(Stage::NAMES), bytes: u64 = Bytes };
    3 Variant "variants" Probe true false "a program the driver made from one of the title's"
        { shader: u64 = Id("shaders"), driver: u64 = Handle, bytes: u64 = Bytes };
    4 Pipeline "pipelines" Probe true true "one of the title's pipeline states"
        { id: u64 = Id("pipelines"), kind: PipelineKind = Kind::Enum(PipelineKind::NAMES), driver: u64 = Handle }
        [shaders = Id("shaders")];
    5 Resource "resources" Probe true true "a buffer, texture, heap or pool of the title's or ours"
        {
            id: u64 = Id("resources"),
            kind: ResourceKind = Kind::Enum(ResourceKind::NAMES),
            origin: Origin = Kind::Enum(Origin::NAMES),
            format: u32 = Number,
            width: u64 = Count,
            height: u32 = Count,
            depth: u32 = Count,
            mips: u32 = Count,
            bytes: u64 = Bytes,
            address: u64 = Handle,
        };
    6 Gone "gone" Probe false false "a resource the title or we let go"
        { resource: u64 = Id("resources") };
    7 File "files" Probe true true "a file the title reads"
        { id: u64 = Id("files"), bytes: u64 = Bytes };
    8 List "lists" Probe true false "a command buffer the card runs, and the title's list it records, if any"
        { id: u64 = Id("lists"), frame: u64 = Number, driver: u64 = Handle, owner: u64 = Handle };
    9 Pass "passes" Probe true false "a run of the title's calls in a list that draw into the same targets, by their formats"
        {
            id: u64 = Id("passes"),
            list: u64 = Id("lists"),
            first: u32 = Count,
            width: u32 = Count,
            height: u32 = Count,
            colors: u64 = Number,
            depth: u32 = Number,
        };
    10 PassEnd "pass ends" Probe false false "where a pass ends, by the command after its last"
        { pass: u64 = Id("passes"), end: u32 = Count };
    11 Submit "submits" Probe true false "lists the title hands to a queue together"
        { id: u64 = Id("submits"), queue: u64 = Id("queues"), frame: u64 = Number }
        [lists = Id("lists")];
    12 Present "presents" Probe false false "a step of a present, from the title's ask to the screen"
        { id: u64 = Id("presents"), frame: u64 = Number, step: PresentStep = Kind::Enum(PresentStep::NAMES), at: u64 = Raw };
    13 State "states" Driver true false "what the driver had bound for a command: its pipeline and programs"
        { id: u64 = Id("states"), pipeline: u64 = Handle }
        [programs = Handle];
    14 Commands "commands" Driver false false "commands of a list as the driver recorded them: kind, state and the title's call"
        { list: u64 = Id("lists"), first: u32 = Count }
        [packed = Number];
    15 Stamps "stamps" Probe false false "when the card ended each command of a list, the first its start"
        { list: u64 = Id("lists"), first: u32 = Count }
        [ticks = Ticks];
    16 Recorded "recorded" Probe false false "a list closed: how many commands, how many stamped, how many not"
        { list: u64 = Id("lists"), commands: u32 = Count, stamped: u32 = Count, unstamped: u32 = Count };
    17 Clock "card clock" Probe false false "the card's clock beside ours"
        { ticks: u64 = Ticks, at: u64 = Raw, period_fs: u64 = Number };
    18 Call "title calls" Probe false false "a call of the title's into a list, by its number in the list"
        { list: u64 = Id("lists"), index: u32 = Count, slot: u32 = Number };
    19 Starts "starts" Probe false false "when the card began each command of a deep list, past the counters read after the one before"
        { list: u64 = Id("lists"), first: u32 = Count }
        [ticks = Ticks];
    20 Move "moves" Probe false false "bytes that went from one place to another, and why"
        {
            cause: Cause = Kind::Enum(Cause::NAMES),
            what: u64 = Number,
            bytes: u64 = Bytes,
            from: Place = Kind::Enum(Place::NAMES),
            to: Place = Kind::Enum(Place::NAMES),
            asked: u64 = At,
            done: u64 = At,
        };
    21 Pages "pages" Probe false false "pages of the card's page table shown, hidden or zeroed at an address"
        { step: PageStep = Kind::Enum(PageStep::NAMES), address: u64 = Handle, pages: u64 = Count, bytes: u64 = Bytes, pool: u64 = Number };
    22 Allocation "allocations" Probe true false "memory made, where it lives, and for what"
        {
            id: u64 = Id("allocations"),
            place: Place = Kind::Enum(Place::NAMES),
            bytes: u64 = Bytes,
            origin: Origin = Kind::Enum(Origin::NAMES),
            resource: u64 = Id("resources"),
        };
    23 Freed "frees" Probe false false "memory let go"
        { allocation: u64 = Id("allocations"), bytes: u64 = Bytes };
    24 Bound "binds" Probe false false "a resource put on memory"
        { resource: u64 = Id("resources"), allocation: u64 = Id("allocations"), offset: u64 = Bytes, bytes: u64 = Bytes };
    25 Lives "residency" Probe false false "where the bytes a deep frame bound live: vram and gtt are our pages on the card and on its ram side, ram the title's own pages the card reads in place, nowhere no memory under the address"
        { frame: u64 = Number, place: Place = Kind::Enum(Place::NAMES), bound: Binding = Kind::Enum(Binding::NAMES), bytes: u64 = Bytes, ranges: u64 = Count };
    26 DriverMemory "driver memory" Driver false false "memory the driver made or let go"
        { handle: u64 = Handle, bytes: u64 = Bytes, place: Place = Kind::Enum(Place::NAMES), made: bool = Count, flags: u64 = Number };
    30 Compile "compiles" Probe false false "a program made, and which cache had it"
        { shader: u64 = Id("shaders"), cache: Cache = Kind::Enum(Cache::NAMES), took: u64 = Nanos };
    31 Counter "counters" Probe false false "a value our code reports"
        { site: u32 = Number, value: u64 = Number };
    32 Marked "marks" Probe false false "a moment you marked with the key"
        { frame: u64 = Number };
    33 Waker "wakes" Recorder false false "who woke a thread, from the kernel"
        { waker: u32 = Number, wakee: u32 = Number, process: u32 = Number };
    34 Syscall "syscalls" Recorder false false "a system call of a title thread that took 50 µs or more, from the kernel"
        { number: u32 = Number, took: u64 = Took, ioctl: u64 = Number, result: u64 = Number };
    35 Job "card jobs" Recorder false false "a job the kernel's scheduler gave the card"
        { ring: u32 = Number, context: u64 = Number, seqno: u64 = Number, queued: u64 = At, ran: u64 = At, done: u64 = At, ioctl: u64 = Number };
    36 Evicted "evictions" Recorder false false "a buffer the kernel moved between vram and gtt"
        { bytes: u64 = Bytes, from: Place = Kind::Enum(Place::NAMES), to: Place = Kind::Enum(Place::NAMES), buffer: u64 = Handle };
    37 PageTable "page table" Recorder false false "entries of the card's page table the kernel wrote"
        { start: u64 = Handle, entries: u64 = Count, flags: u64 = Number };
    38 Reclaim "reclaim" Recorder false false "time a title thread spent reclaiming memory in the kernel"
        { took: u64 = Took, pages: u64 = Count };
    39 Op "ops" Recorder false false "an instruction the processor followed to retirement (AMD IBS): where, how long, and how its load went"
        { frame: u32 = Number, retire: u32 = Count, latency: u32 = Count, flags: u64 = Number, source: u32 = Number, address: u64 = Handle, waited: u32 = Count };
    40 Counters "cpu counters" Recorder false false "the processor's counters for a thread since its last row"
        { instructions: u64 = Count, cycles: u64 = Count, misses: u64 = Count, ran: u64 = Took, tlb: u64 = Count };
    41 Deep "deep frames" Probe false false "a frame recorded deep, each command alone on the card, and why"
        { frame: u64 = Number, why: DeepWhy = Kind::Enum(DeepWhy::NAMES) };
    42 CardCounts "card counts" Probe false false "what the card counted for one command of a deep frame: invocations, vertices and primitives, cache requests and misses, and the cycles each kind of wave was in flight"
        { list: u64 = Id("lists"), index: u32 = Count, counted: Counted = Kind::Enum(Counted::NAMES), count: u64 = Count };
    44 Unattributed "unattributed" Recorder false false "what a ledger did not close by, a frame"
        { frame: u64 = Number, ledger: Ledger = Kind::Enum(Ledger::NAMES), amount: u64 = Number };
    46 Checkpoint "checkpoints" Probe false true "a stop of a scripted route, by its name: on the way to it, arrived, or left"
        { id: u64 = Id("checkpoints"), step: RouteStep = Kind::Enum(RouteStep::NAMES) };
    47 Held "held" Probe false false "bytes held on the card or on its ram side: the kernel's count for the process beside ours, by owner"
        { place: Place = Kind::Enum(Place::NAMES), owner: Owner = Kind::Enum(Owner::NAMES), bytes: u64 = Bytes };
    48 Origins "origins" Driver false false "who issued each command of a list: the frame, plus one, of the call in our code that reached Vulkan, and above it the slot, plus one, of the title's call it was under"
        { list: u64 = Id("lists"), first: u32 = Count }
        [words = Number];
    49 Details "details" Driver false false "what each command of a list worked on: an image's size and format, a flush's bits, a count"
        { list: u64 = Id("lists"), first: u32 = Count }
        [words = Number];
    50 Asked "title memory" Probe false false "memory the title asked for: where, how much, and how it said each processor reaches it"
        { address: u64 = Handle, bytes: u64 = Bytes, protection: u32 = Number, kind: u32 = Number, flags: u64 = Number };
    51 Mapped "mappings" Recorder false false "what the title's process had mapped at a moment, runs of the same kind joined: where, how much, what backs it"
        { taken: u32 = Count, address: u64 = Handle, bytes: u64 = Bytes, backing: Backing = Kind::Enum(Backing::NAMES), access: u32 = Number, parts: u32 = Count };
    52 Bare "bare frames" Probe false false "from this frame on the card's commands go unstamped, or stamped again: what the stamps cost shows between the two"
        { frame: u64 = Number, bare: bool = Count };
    53 Silicon "silicon" Driver false false "the device that executed the command buffers"
        { units: u32 = Count, simd: u32 = Count, waves: u32 = Count, mhz: u32 = Number, gbps: u32 = Number, pcie_mbps: u32 = Number, bus_bits: u32 = Count, gfx12: bool = Count };
    54 Native "native" Driver false false "the executable bound to a state after driver compilation"
        { state: u64 = Id("states"), stage: Stage = Kind::Enum(Stage::NAMES), wave: u32 = Count, vgprs: u32 = Count, sgprs: u32 = Count, spilled_v: u32 = Count, spilled_s: u32 = Count, scratch: u32 = Bytes, lds: u32 = Bytes, code: u32 = Bytes, waves: u32 = Count };
    55 Bank "banks" Driver false false "enabled hardware counters for this list, one bit per card slot"
        { list: u64 = Id("lists"), mask: u64 = Number };
    56 Semaphore "semaphores" Probe false false "a semaphore waited on or signalled by a queue submission"
        { submit: u64 = Id("submits"), semaphore: u64 = Handle, value: u64 = Number, stages: u64 = Number, signal: bool = Count };
    57 ProfilingLock "profiling lock" Probe false false "the hardware profiling lock can change GPU clocks while held"
        { supported: bool = Count, acquired: bool = Count };
    58 RayBuild "ray builds" Probe false false "one acceleration structure command, numbered among builds in its list; primitives count instances for a top-level build"
        { list: u64 = Id("lists"), ordinal: u32 = Count, top: bool = Count, structures: u32 = Count, updates: u32 = Count, rehydrated: u32 = Count, primitives: u64 = Count, scratch: u64 = Bytes };
    45 Syscalls "syscall totals" Recorder false false "a thread's system calls of one kind over a tenth of a second: how many, how long in all"
        { number: u32 = Number, ioctl: u64 = Number, count: u64 = Count, took: u64 = Took };
}

pub fn fact(code: u16) -> Option<&'static Fact> {
    FACTS.iter().find(|fact| fact.code == code)
}

pub fn by_table(table: &str) -> Option<&'static Fact> {
    FACTS.iter().find(|fact| fact.table == table)
}

pub const PACK_KIND: u32 = 56;
pub const PACK_STATE: u32 = 32;
pub const STATE_MASK: u64 = (1 << 24) - 1;
pub const DEEP_WORDS: u32 = 1024;
pub const DEEP_COUNTS: u32 = 14;
pub const DEEP_START: u32 = 15;
pub const DEEP_CARD: u32 = 16;
pub const DEEP_END: u32 = DEEP_WORDS - 1;
const _: () = assert!(card_at(CARD.len()) <= DEEP_END);
const HOOKS: &str = "fact state+fresh room deep+bank origin";

#[derive(Clone, Copy, Debug)]
pub struct CardSlot {
    pub name: &'static str,
    pub counted: Counted,
    pub room: u32,
}

pub const CARD: &[CardSlot] = &[
    CardSlot { name: "l0 requests", counted: Counted::L0Requests, room: 64 },
    CardSlot { name: "l0 misses", counted: Counted::L0Misses, room: 64 },
    CardSlot { name: "l2 requests", counted: Counted::L2Requests, room: 32 },
    CardSlot { name: "l2 misses", counted: Counted::L2Misses, room: 32 },
    CardSlot { name: "busy", counted: Counted::Busy, room: 1 },
    CardSlot { name: "pre-raster busy", counted: Counted::PreRasterBusy, room: 8 },
    CardSlot { name: "pixel busy 0", counted: Counted::PixelBusy, room: 8 },
    CardSlot { name: "pixel busy 1", counted: Counted::PixelBusy, room: 8 },
    CardSlot { name: "pixel busy 2", counted: Counted::PixelBusy, room: 8 },
    CardSlot { name: "pixel busy 3", counted: Counted::PixelBusy, room: 8 },
    CardSlot { name: "compute busy", counted: Counted::ComputeBusy, room: 8 },
    CardSlot { name: "waves", counted: Counted::Waves, room: 8 },
    CardSlot { name: "valu", counted: Counted::Valu, room: 48 },
    CardSlot { name: "salu", counted: Counted::Salu, room: 48 },
    CardSlot { name: "valucycles", counted: Counted::ValuCycles, room: 48 },
    CardSlot { name: "vmemloads", counted: Counted::VmemLoads, room: 48 },
    CardSlot { name: "vmemstores", counted: Counted::VmemStores, room: 48 },
    CardSlot { name: "smem", counted: Counted::Smem, room: 48 },
    CardSlot { name: "lds", counted: Counted::Lds, room: 48 },
    CardSlot { name: "reads32", counted: Counted::Reads32, room: 32 },
    CardSlot { name: "reads64", counted: Counted::Reads64, room: 32 },
    CardSlot { name: "reads128", counted: Counted::Reads128, room: 32 },
    CardSlot { name: "reads256", counted: Counted::Reads256, room: 32 },
    CardSlot { name: "writes", counted: Counted::Writes, room: 32 },
    CardSlot { name: "writes64", counted: Counted::Writes64, room: 32 },
    CardSlot { name: "waves32", counted: Counted::Waves32, room: 8 },
    CardSlot { name: "waves64", counted: Counted::Waves64, room: 8 },
    CardSlot { name: "items", counted: Counted::Items, room: 8 },
    CardSlot { name: "wavecycles", counted: Counted::WaveCycles, room: 8 },
    CardSlot { name: "sqcycles", counted: Counted::SqCycles, room: 8 },
    CardSlot { name: "sqbusy", counted: Counted::SqBusy, room: 8 },
    CardSlot { name: "valuitems", counted: Counted::ValuItems, room: 48 },
    CardSlot { name: "reads", counted: Counted::Reads, room: 32 },
    CardSlot { name: "writes32", counted: Counted::Writes32, room: 32 },
    CardSlot { name: "writes128", counted: Counted::Writes128, room: 32 },
    CardSlot { name: "writes256", counted: Counted::Writes256, room: 32 },
];

pub const fn card_at(slot: usize) -> u32 {
    let mut at = DEEP_CARD;
    let mut i = 0;
    while i < slot {
        at += CARD[i].room;
        i += 1;
    }
    at
}

const _: () = assert!(CARD.len() <= 64 && Counted::NAMES.len() <= 64);

impl PresentStep {
    pub fn outcome(self) -> Option<&'static str> {
        match self {
            Self::Asked | Self::Handed => None,
            Self::Unconfirmed => Some("unconfirmed"),
            Self::Shown => Some("shown"),
            Self::Unseen => Some("unseen"),
            Self::Late => Some("late"),
            Self::Lost => Some("lost"),
        }
    }
}

impl Counted {
    pub fn summed(self) -> bool {
        !matches!(self, Self::Busy | Self::PreRasterBusy | Self::PixelBusy | Self::ComputeBusy)
    }
}

pub const ORIGIN_SITE: u64 = (1 << 48) - 1;
pub const ORIGIN_ENTRY: u32 = 48;
pub const DETAIL_WIDTH: u64 = 0xffff;
pub const DETAIL_HEIGHT: u32 = 16;
pub const DETAIL_FORMAT: u32 = 32;
pub const DETAIL_FORMAT_MASK: u64 = 0xfff;
pub const DETAIL_LAYERS: u32 = 44;
pub const DETAIL_LAYERS_MASK: u64 = 0xff;
pub const DETAIL_LEVELS: u32 = 52;
pub const DETAIL_LEVELS_MASK: u64 = 0xf;

pub fn pack(kind: Command, state: u64, call: u32) -> u64 {
    (kind as u64) << PACK_KIND | (state & STATE_MASK) << PACK_STATE | u64::from(call)
}

pub fn unpack(packed: u64) -> (Option<Command>, u64, u32) {
    (Command::from_value(packed >> PACK_KIND), (packed >> PACK_STATE) & STATE_MASK, packed as u32)
}

pub fn digest() -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    let mut eat = |bytes: &[u8]| {
        for &byte in bytes {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        }
    };
    eat(&[PACK_KIND as u8, PACK_STATE as u8]);
    eat(&STATE_MASK.to_le_bytes());
    eat(HOOKS.as_bytes());
    eat(&DEEP_WORDS.to_le_bytes());
    eat(&DEEP_START.to_le_bytes());
    eat(&DEEP_CARD.to_le_bytes());
    eat(&DEEP_END.to_le_bytes());
    for layout in [DETAIL_HEIGHT, DETAIL_FORMAT, DETAIL_LAYERS, DETAIL_LEVELS] {
        eat(&layout.to_le_bytes());
    }
    for slot in CARD {
        eat(slot.name.as_bytes());
        eat(&slot.room.to_le_bytes());
    }
    for fact in FACTS.iter().filter(|fact| matches!(fact.source, Source::Driver)) {
        eat(&fact.code.to_le_bytes());
        for field in fact.fields.iter().chain(fact.list.iter()) {
            eat(field.name.as_bytes());
            eat(&[field.kind.code()]);
            if let Kind::Enum(names) = field.kind {
                for name in names {
                    eat(name.as_bytes());
                }
            }
        }
    }
    for names in [Command::NAMES, Place::NAMES] {
        for name in names {
            eat(name.as_bytes());
        }
    }
    hash
}

fn snake(text: &str) -> String {
    let mut out = String::new();
    for (at, c) in text.chars().enumerate() {
        if c.is_ascii_uppercase() && at > 0 {
            out.push('_');
        }
        out.push(c.to_ascii_uppercase());
    }
    out
}

fn upper(text: &str) -> String {
    text.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' }).collect()
}

pub fn c_header() -> String {
    let mut out = String::new();
    let _ = writeln!(out, "/* made by `pengvin profiling schema --c` from crates/pengvin-probe/src/facts.rs */");
    let _ = writeln!(out, "#ifndef PENGVIN_PROBE_H\n#define PENGVIN_PROBE_H\n\n#include <stdint.h>\n");
    let _ = writeln!(out, "#define PV_SCHEMA 0x{:016x}ull", digest());
    let _ = writeln!(out, "#define PV_PACK_KIND {PACK_KIND}\n#define PV_PACK_STATE {PACK_STATE}\n#define PV_STATE_MASK 0x{STATE_MASK:x}ull\n");
    let _ = writeln!(
        out,
        "/* a deep list's slot, in 64-bit words: the stamp when the command ended, the card's pipeline statistics as\n * SAMPLE_PIPELINESTAT writes them, the stamp when the next command began, then each card counter's room of\n * one 64-bit value an instance, left zero past the card's instances */"
    );
    let _ = writeln!(out, "#define PV_DEEP_WORDS {DEEP_WORDS}\n#define PV_DEEP_COUNTS {DEEP_COUNTS}\n#define PV_DEEP_START {DEEP_START}\n#define PV_DEEP_CARD {DEEP_CARD}\n#define PV_DEEP_END {DEEP_END}");
    let _ = writeln!(
        out,
        "/* a command's detail: an image's width, height, format, layers and levels for clears, copies, blits and resolves;\n * the flush bits of a cache flush; the bytes of a buffer copy, fill or update; the groups of a dispatch;\n * the vertices and instances of a draw */"
    );
    let _ = writeln!(
        out,
        "#define PV_DETAIL_HEIGHT {DETAIL_HEIGHT}\n#define PV_DETAIL_FORMAT {DETAIL_FORMAT}\n#define PV_DETAIL_FORMAT_MASK 0x{DETAIL_FORMAT_MASK:x}ull\n#define PV_DETAIL_LAYERS {DETAIL_LAYERS}\n#define PV_DETAIL_LAYERS_MASK 0x{DETAIL_LAYERS_MASK:x}ull\n#define PV_DETAIL_LEVELS {DETAIL_LEVELS}\n#define PV_DETAIL_LEVELS_MASK 0x{DETAIL_LEVELS_MASK:x}ull"
    );
    for (at, slot) in CARD.iter().enumerate() {
        let _ = writeln!(out, "#define PV_CARD_{} {}\n#define PV_CARD_{}_ROOM {}", upper(slot.name), card_at(at), upper(slot.name), slot.room);
    }
    out.push('\n');
    for (name, _, variants) in ENUMS {
        for (value, variant) in variants.iter().enumerate() {
            let _ = writeln!(out, "#define PV_{}_{} {value}", snake(name), snake(variant));
        }
        out.push('\n');
    }
    for fact in FACTS.iter().filter(|fact| matches!(fact.source, Source::Driver)) {
        let name = upper(fact.table);
        let _ = writeln!(out, "#define PV_FACT_{name} {}", fact.code);
        let _ = writeln!(out, "#define PV_FACT_{name}_FIELDS {}", fact.fields.len());
        for (at, field) in fact.fields.iter().enumerate() {
            let _ = writeln!(out, "#define PV_FACT_{name}_{} {at}", upper(field.name));
        }
        out.push('\n');
    }
    let _ = writeln!(
        out,
        "struct pv_hooks {{\n   uint64_t schema;\n   void *user;\n   void (*fact)(void *user, uint32_t code, const uint64_t *fields, uint32_t count);\n   uint64_t (*state)(void *user, uint64_t pipeline, const uint64_t *programs, uint32_t count);\n   uint64_t (*room)(void *user, uint64_t list, uint32_t *capacity);\n   uint32_t (*deep)(void *user, uint64_t list);\n   uint64_t (*origin)(void *user);\n}};\n"
    );
    let _ = writeln!(
        out,
        "static inline void\npv_fact(const struct pv_hooks *hooks, uint32_t code, const uint64_t *fields, uint32_t count)\n{{\n   if (hooks && hooks->fact)\n      hooks->fact(hooks->user, code, fields, count);\n}}\n"
    );
    let _ = writeln!(out, "#endif");
    out
}

pub fn describe() -> String {
    let mut out = String::new();
    for fact in FACTS {
        let what = if fact.entity { "entity" } else { "fact" };
        let _ = writeln!(out, "{:>3} {} ({what}): {}", fact.code, fact.table, fact.about);
        for field in fact.fields.iter().chain(fact.list.iter()) {
            let list = if fact.list.is_some_and(|list| list.name == field.name) { "[] " } else { "" };
            let kind = match field.kind {
                Kind::Id(table) => format!("id of {table}"),
                Kind::At | Kind::Raw => "a moment".to_owned(),
                Kind::Took | Kind::Nanos => "a time".to_owned(),
                Kind::Ticks => "card ticks".to_owned(),
                Kind::Bytes => "bytes".to_owned(),
                Kind::Count => "count".to_owned(),
                Kind::Hash => "hash".to_owned(),
                Kind::Handle => "handle".to_owned(),
                Kind::Number => "number".to_owned(),
                Kind::Enum(names) => names.join(" | "),
            };
            let _ = writeln!(out, "      {list}{}: {kind}", field.name);
        }
    }
    out
}
