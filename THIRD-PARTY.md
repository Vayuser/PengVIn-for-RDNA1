# Third-party notices

## ViceHook

Parts of `crates/pengvin-loader/src/route/downtown.rs` follow ViceHook's
script-thread election and vehicle spawn implementation
(<https://github.com/0x000NULL/vicehook>, MIT).

MIT License

Copyright (c) 2026 Ethan Aldrich

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

## Native database

The native ids, names and argument layouts in `route/downtown.rs` follow the
title's NativeDB from ScriptHook VI
(<https://github.com/modpapi/scripthook-vi>), licensed under CC BY 4.0
(<https://creativecommons.org/licenses/by/4.0/>), as carried by ViceHook's
`sdk/inc/natives.h`. The MIT text above covers ViceHook's own code; the
database is attributed here separately.

## F11 menu research

The menu uses vehicle keys and native signatures documented by ScriptHook VI's NativeDB,
the categorized 1.0.2.1 vehicle catalog compiled by `ragetools/vi-data` and
[VISE](https://github.com/letilav0/VISE),
the autosave native identified by VISE,
weather IDs and an airport waypoint documented by [Kerosene](https://github.com/ACDevkit/Kerosene),
and the story wallet inventory layout documented by
[gta6-mod-sdk](https://github.com/KillianG/gta6-mod-sdk) and VISE.

## Vignette and depth of field

`apps/pengvin/src/vignette.rs` follows `crates/larp-hle/src/screenfx.rs` of
freaky-larp (<https://gitlab.com/freaky-larp-group/freaky-larp>, GPL-3.0-or-later,
commits `cf2a9b1` by `DrinkYourKoolAid` and `52af8ad` by `gamingwithhomie`):
the call that builds the title's post-processing settings, the time-of-day
values of the vignette and the screen gradient that are made to do nothing
around it, and the requested vignettes that are dropped and put back. The
addresses and indices were read again in build 1.0.2.1 before use.

The depth of field's code patch (`depth_of_field` in
`crates/pengvin-game/src/hooks/table.rs`) follows research on build 1.0.2.1
shared by the `larp` community: the store of the mode in use that is left out
so every reader of the mode treats depth of field as absent.

## Vesuvite and larp

Parts of `crates/pengvin-gpu/src/vk/ngx.rs` (NGX constants, `repr(C)` Vulkan
resource layouts, and the Itanium C++ ABI `NVSDK_NGX_Parameter` vtable layout
and call wrappers) are adapted from `UMCEKO/vesuvite`
(<https://github.com/UMCEKO/vesuvite>, author `umceko`, `crates/larp-gpu-vk/src/upscale.rs`,
original commit `9744f99`, audited at revision `e898c77`), which builds on
upstream `gamingwithhomie/larp` (<https://github.com/gamingwithhomie/larp>).
Both repositories are licensed under GPL-3.0-or-later, the same license as
this repository (see `LICENSE`).

Modified for PengVIn (2026-12-07): the file holds the constants, layouts and
`NVSDK_NGX_Parameter` call wrappers, with offline layout tests, and a header
note that the driver answers the per-feature extension queries with
`FAIL_NotImplemented`, so `NVSDK_NGX_VULKAN_RequiredExtensions` supplies them.
No NVIDIA SDK header, library, or snippet is
included in this repository.

`crates/pengvin-game/src/pager.rs` and `pager/` (the allocator of streamed memory
that takes the title's pager's place) are adapted from `UMCEKO/vesuvite`
`crates/larp-gpu/src/pager.rs` at `896443e`: the buddy allocator, the small
pages, the budget counters and the release checks. The title's counters, the
system and the storage queue sit behind the `Counters` and `Host` traits, the
map is read into plain sizes by the caller, and the counters, breach reports
and tests are rewritten.

`crates/pengvin-win32/src/winsock.rs` is adapted in part from the same
repository's `crates/larp-win32-linux/src/net_stub/winsock.rs` (revision
`08f1e73`): Winsock calls carried by the host's sockets, the `SOL_SOCKET`
option table, and `ioctlsocket`'s `FIONBIO`/`FIONREAD`. Modified for PengVIn
(2026-12-07): only descriptors made here are sockets, Windows `sockaddr`s
(`AF_INET6` 23) are translated both ways, errors map to Winsock's numbers,
`SO_LINGER` and the timeouts take their Winsock shapes, `select` runs over
`poll`, and the Wine path's network guard decides what is reachable
(loopback only, wildcard binds narrowed, names other than `localhost` and IP
literals not found) where Vesuvite refuses non-loopback binds and connects.

Parts of the native exception dispatch in `crates/pengvin-loader/src/seh/` are
adapted from the same repository at revision `08f1e73`
(`crates/larp-loader/src/linux/seh/unwind.rs`, `capture.rs`, `dispatch.rs`
and `crates/larp-loader/src/linux/signal.rs`): the step of
`RtlVirtualUnwind` (epilog recognition, chained records, machine frames,
the establisher frame), the register layout of `RtlCaptureContext`, the walk
of `RtlDispatchException` and `RtlUnwindEx`, and the mapping of Linux fault
signals to Windows exception codes.

Modified for PengVIn (2026-12-07): the unwind reads its stack through a
reader that cannot fault and records `KNONVOLATILE_CONTEXT_POINTERS`;
an epilog's `lea rsp` must use the frame register; the dispatch calls every
handler through frames with unwind data of their own, so a walk from inside a
handler crosses ours to the exception's context, and answers nested
exceptions and collided unwinds; `RtlRestoreContext` runs
`STATUS_UNWIND_CONSOLIDATE` callbacks (the C++ `catch` blocks of the title's
own `vcruntime140`) and `STATUS_LONGJUMP`, and restores with `iretq`
instead of writing below the target's stack; a fault is dispatched on the
faulting thread's stack, not in the signal handler, with its extended state
saved and restored; a general protection fault is told apart by trap number
and error code (`__fastfail`, `int 2c`, privileged instructions); signals
that are not the title's go to the handler installed before ours; the
fallback frame walks (`bridge_non_pdata_frame`) are not ported.

The model of streamed textures under handles in
`crates/pengvin-gpu/src/d3d12x/streamed_textures.rs` and `streamed_textures/`
(the handles' shape and generations, the kinds, a handle's changes and their
completion in order, the read buffers' landed coverage and holds, and the queue
of uploads, card copies and exchanges, with their tests) is adapted from the same
repository at revision `21bddfb` (`crates/larp-gpu/src/mips.rs`,
`mips/reads.rs`, `mips/complete.rs`, `mips/lock_tests.rs`).

Modified for PengVIn (2026-12-08): the model is an object of its own over an
opaque host texture and upload, with no card object, descriptor, layout or
storage queue in it; the caller detiles a landed buffer and hands it back; a
loaded handle is a kind of its own; the kept textures, the CPU readers' images
and the lock timings are not carried.

The hook table in `crates/pengvin-game/src/hooks/` (`Function`, `Load`, `Pieces`,
`StreamedChunks`, `StreamPager`, `ReadbackCalls` and the retail build's offsets and
byte strings for those groups) is adapted from the same repository at revision
`08f1e73` (`crates/larp-game/src/hooks.rs`, `hooks/pieces.rs`, `hooks/writes.rs`,
`hooks/systems.rs`, `hooks/table.rs`).

Modified for PengVIn (2026-12-08): the byte strings are compared in one call
before any hook is placed (`Hooks::verify`), a mismatch is an error naming the
group and the entry, and a hash other than the retail build has no table;
the D3D12 constant-alignment offsets are not carried.

The hook table's `mips` group in `crates/pengvin-game/src/hooks/mips.rs` (`Mips`,
`CallSite`, `ViewFill`, `ViewTexture`, `ViewLayout`, `MipsCalls`, `MipsGlobals` and
the retail build's offsets and byte strings for streamed and loaded textures) is
adapted from the same repository at revision `21bddfb`
(`crates/larp-game/src/mips.rs`).

Modified for PengVIn (2026-12-08): a group of `Hooks`, compared with the other
groups by `Hooks::verify` before any hook is placed, where Vesuvite keeps a table
of its own; the colour ramp's two call sites are byte strings of the group; the
five fills that open with a RIP-relative test of their view list its displacement.

The texture heap in `crates/pengvin-gpu/src/vk/texture_heap.rs` and `texture_heap/`
(blocks of 64 MiB that stay, the small textures of up to 128 KiB in blocks of
their own, and a texture larger than a block given memory of its own) follows
the design of the same repository at revision `21bddfb`
(`crates/larp-gpu/src/texheap.rs`, `crates/larp-gpu/d3d12ma/shim.cpp`).

Modified for PengVIn (2026-12-08): a Vulkan sub-allocator of our own instead of
D3D12 Memory Allocator; a block that empties is kept rather than returned to
the driver; blocks are by memory type and class only, without the D3D12 heap
tier's split of render and depth targets; the 4 KiB placement is left to the
image's own creation (`VK_MESA_image_alignment_control` where the driver has
it) and the heap honours whatever alignment the driver reports; the card
budget's say over a new block is not carried.

The host textures of streamed textures in `crates/pengvin-gpu/src/d3d12x/host_textures.rs`
and `host_textures/` (which levels of a change a landed read buffer holds whole, by
their places in the console layout; the ops recorded ahead of a submission, the
uploads first, a texture given its layout where an op first names it, then the
card copies, and the handles' shows once the submission is made) are adapted from
the same repository at revision `21bddfb` (`crates/larp-gpu/src/mips/detile.rs`,
`crates/larp-gpu/src/host/linux/copy_sends.rs`).

Modified for PengVIn (2026-12-08): the landed bytes are not detiled on the CPU into
upload memory but staged as they are, for our compute retiler to read on the card
at the staging buffer's address as if the whole image were there, so no layout is
relocated; no CPU image or piece hash is made; the images stay in the general
layout, with memory barriers between the uploads and the copies in place of state
transitions; the shows go to a seam rather than remaking descriptors.

The descriptor seam of streamed textures in
`crates/pengvin-gpu/src/d3d12x/descriptors/handle_views.rs` and `handle_views/` (what a placed
view's record carries for a texture under a handle: the handle where the address was, the full
description and the levels from the view's own most detailed level; a view's levels in its host
texture's own, clamped to the first it holds; the slots showing a handle made again after its
show) is adapted from the same repository at revision `21bddfb`
(`crates/larp-gpu/src/mips/reads.rs`, `crates/larp-gpu/src/resource/placed.rs`,
`crates/larp-gpu/src/texevents/shows.rs`, `crates/larp-gpu/src/texevents/handles.rs`,
`crates/larp-gpu/src/host/linux/copy_sends.rs`, `apps/larp/src/mips/views.rs`).

Modified for PengVIn (2026-12-08): the record is decoded with our descriptor path's own view key,
so the level count, layers and clamp are read as a placed view's always are; a storage view or a
buffer at a handle is refused. A handle's views are host views in slots of our indexed set 0, and
a show repoints those slots at views of the new texture, the old views and texture retired after
the lists that can read them, in place of remaking host heap slots from their records; a show of
a handle released is dropped by the registry's own entries, opened and closed with the handles.

`crates/pengvin-hle/src/modules/audio/wasapi/spatial.rs` is adapted in part from
the same repository at revision `08f1e73`
(`crates/larp-win32-linux/src/audio_media/spatial_client.rs`, `spatial_stream.rs`
and `audio_media.rs`): the static objects' positions answered by
`ISpatialAudioClient::GetStaticObjectPosition`, `ISpatialAudioClient2`'s
`IsOffloadCapable` and `GetMaxFrameCountForCategory`, the stream's `IAudioClock`
service, and an object's end of stream, activity and volume.

Modified for PengVIn (2026-12-07): the stream renders through our own WASAPI
`IAudioClient` and its sink, and its event is that client's period, instead of
an SDL stream and a pacing thread; activation, validation and error codes follow
Wine's `mmdevapi` (`dlls/mmdevapi/spatialaudio.c`, behaviour only, no code);
`IAudioFormatEnumerator`'s IID is the SDK's (`DCDAA858-895A-4A22-A5EB-67BDA506096D`);
dynamic objects are refused (none available) instead of panned; the bottom
objects have positions; each static object is folded into the output layout
instead of a fixed stereo pan.

The read-buffer destinations of DirectStorage requests in
`crates/pengvin-hle/src/modules/dstorage/read_buffers.rs` and their use in
`crates/pengvin-hle/src/modules/dstorage.rs` (where a request's address destination lies, asked at
its enqueue and kept with the request; one inside a read buffer written there with nothing
announced and told landed before the status entry after it, its hold dropped with a request
dropped unrun; one refused failing with `E_INVALIDARG`) are adapted from the same repository at
revision `21bddfb` (`crates/larp-hle/src/modules/dstorage.rs`,
`crates/larp-hle/src/modules/dstorage/execute.rs`).

Modified for PengVIn (2026-12-08): the consumer is a registered trait object rather than a call
into the GPU crate, and no consumer is registered yet; page destinations are title memory without
asking; the hold names the memory written, and a request larger than it fails; the keep, the
stream log's landing check and the page record are skipped for a read buffer; the staging budget
is not given back early for one.

`crates/pengvin-loader/src/detour.rs` (the native detour, #755 P162b) follows the design of `UMCEKO/vesuvite`'s `crates/larp-loader/src/detour.rs` (read at
revision `5ea4ddc`): an `E9` jump over the function's first whole instructions to a relay and a
copy of those instructions in a page near it, the displaced bytes named by the caller and compared
with the image first, RIP-relative fields aimed again, and no write when anything is refused. Its
module description is adapted from there. Modified for PengVIn (2026-12-08): the stub memory is
PengVIn's `near` slabs instead of Vesuvite's near pages, the entry is written through
`pengvin_linux::mem::patch` (which restores the page's earlier protections) instead of its
`mprotect` pair, and only `detour` is taken here (`replace` and `call_site` in `replace.rs`, below;
not `near_data`, `patch` or `call_stub`).

`crates/pengvin-loader/src/replace.rs` (title functions replaced whole and direct calls pointed
elsewhere, for the pager and the streamed textures of #1260 NV05 and NV06) follows the design of
`replace` and `call_site` in the same Vesuvite file (read at revision `21bddfb`): the entry's bytes
named by the caller and compared with the image first, an `E9` jump at the entry with `int3` over
the rest of those bytes, or an `E8` at a call site, straight to the hook when it is in reach and
otherwise to a `jmp [rip+0]` relay near it, and nothing kept that runs the function as it was. No
lines are copied. Modified for PengVIn (2026-12-08): a group is compared and its relays built
before its first write and written all or none, the writes before a failed one put back (Vesuvite
compares in its callers and panics on a later failure); the relays are PengVIn's `near` stubs; the
writes go through `pengvin_linux::mem::patch`; and the ranges written are remembered, so a second
replacement of one is refused.

`crates/pengvin-shader/src/spirv/rect_gs.rs` (the geometry stage that draws the console's rect
list as two triangles where the card has no rect lists, #755 U80j) follows the design of
`UMCEKO/vesuvite`'s `crates/larp-shader/src/emit_spirv/lower_io/rect_list.rs` (read at revision
`08f1e73`): the fourth vertex found by a select chain over the corners, `a + b - corner`, and the
primitive id forwarded to every vertex emitted. No lines are copied. Modified for PengVIn
(2026-12-08): it reads the vertex stage's outputs from our translator's SPIR-V (Position, `vec4`
Locations of f32 or f16, clip and cull distances), copies the Locations the pixel stage reads flat
from the first vertex instead of computing them, and keeps a triangle with no corner as it is
(the second triangle empty); integer and non-`vec4` outputs and merged clip and cull rows, which
our translator never writes, are not taken.

The retail render-phase hook in `crates/pengvin-game/src/hooks/render_phases.rs`,
`crates/pengvin-game/src/hooks/table.rs` (`render_phases`), and
`crates/pengvin-loader/src/render_phases.rs` (`frame_render_phase_invoke` at RVA `0x43C_3890` with
its 7-byte prologue, the 32-bit phase id at offset `0x1C`, the 49 phase labels, and the
thread-local active-phase detour) is adapted from upstream `larpcity/larp` (formerly
`gamingwithhomie/larp`, <https://github.com/larpcity/larp>, GPL-3.0-or-later,
`crates/larp-game/src/hooks.rs` and `apps/larp/src/hooks.rs` at revision `f7a5e70`, which builds on
the initial import `85b5b41` / `1c2a608` and adds phase labels 36, 67, and 78 by
`laranjeirajulianoo`).

Modified for PengVIn (2026-12-12): enabled only under `dev.marks` rather than `larp_tracy::ON` or
`LARP_CARD_TIMES`; verified through `RenderPhases::verify` apart from `Hooks::verify`; uses
`extern "win64"`, an RAII `Scope` drop guard so nested scopes and unwinds restore the previous
phase, binary search over the static label table instead of leaking 256 formatted strings, and an
explicit `InstallError::WrittenButUnprotected` error when page reprotection fails after the write.

## larp-villain

`crates/pengvin-loader/src/first_person.rs` (first person as the View button's fourth step, by the
title's own toggle, with its tests) is adapted from larp-villain
(<https://github.com/Villain-GH/larp-villain>, author `villain`,
`crates/larp-loader/src/first_person.rs` at revision `48d3a71`), licensed under GPL-3.0-or-later,
the same license as this repository (see `LICENSE`).

Modified for PengVIn (2026-12-10): switched by the setting `title.first_person` instead of
`LARP_FIRST_PERSON`; the hook takes the title's calling convention on Linux (`win64`); a View press
that asks nothing and the changes of the view state are logged. The camera menu's part is new
here: its list filled in first person too, and first person an entry of the list's own.

## FAudio

`crates/pengvin-hle/src/modules/audio/xaudio2/matrix.rs` is the default
output matrix table of FAudio's `src/matrix_defaults.inl`
(<https://github.com/FNA-XNA/FAudio>, zlib), which FAudio dumped from
Windows XAudio2 2.9. The values are carried as Rust `f32` literals, the
shortest that give the same floats.

Copyright (c) 2011-2024 Ethan Lee, Luigi Auriemma, and the MonoGame Team

This software is provided 'as-is', without any express or implied warranty.
In no event will the authors be held liable for any damages arising from
the use of this software.

Permission is granted to anyone to use this software for any purpose,
including commercial applications, and to alter it and redistribute it
freely, subject to the following restrictions:

1. The origin of this software must not be misrepresented; you must not
claim that you wrote the original software. If you use this software in a
product, an acknowledgment in the product documentation would be
appreciated but is not required.

2. Altered source versions must be plainly marked as such, and must not be
misrepresented as being the original software.

3. This notice may not be removed or altered from any source distribution.

## Splash picture

`splash.svg` is the project's own logo, and `logo-light.svg` (the README's on a
light page) is the same with dark lettering. The earlier `splash.png` and `logo.jpg`
are in the history (`logo.jpg` added in `6e9162f1`).

## Cal Sans

`crates/pengvin-gpu/src/splash_font.rs` holds a few glyphs of Cal Sans SemiBold
rasterised as 8-bit coverage bitmaps (source:
<https://github.com/google/fonts/tree/main/ofl/calsans>, SIL OFL 1.1).

Copyright 2021 The Cal Sans Project Authors (https://github.com/calcom/sans)

SIL OPEN FONT LICENSE Version 1.1 - 26 February 2007
-----------------------------------------------------------

PREAMBLE
The goals of the Open Font License (OFL) are to stimulate worldwide
development of collaborative font projects, to support the font creation
efforts of academic and linguistic communities, and to provide a free and
open framework in which fonts may be shared and improved in partnership
with others.

The OFL allows the licensed fonts to be used, studied, modified and
redistributed freely as long as they are not sold by themselves. The
fonts, including any derivative works, can be bundled, embedded,
redistributed and/or sold with any software provided that any reserved
names are not used by derivative works. The fonts and derivatives,
however, cannot be released under any other type of license. The
requirement for fonts to remain under this license does not apply
to any document created using the fonts or their derivatives.

DEFINITIONS
"Font Software" refers to the set of files released by the Copyright
Holder(s) under this license and clearly marked as such. This may
include source files, build scripts and documentation.

"Reserved Font Name" refers to any names specified as such after the
copyright statement(s).

"Original Version" refers to the collection of Font Software components as
distributed by the Copyright Holder(s).

"Modified Version" refers to any derivative made by adding to, deleting,
or substituting -- in part or in whole -- any of the components of the
Original Version, by changing formats or by porting the Font Software to a
new environment.

"Author" refers to any designer, engineer, programmer, technical
writer or other person who contributed to the Font Software.

PERMISSION & CONDITIONS
Permission is hereby granted, free of charge, to any person obtaining
a copy of the Font Software, to use, study, copy, merge, embed, modify,
redistribute, and sell modified and unmodified copies of the Font
Software, subject to the following conditions:

1) Neither the Font Software nor any of its individual components,
in Original or Modified Versions, may be sold by itself.

2) Original or Modified Versions of the Font Software may be bundled,
redistributed and/or sold with any software, provided that each copy
contains the above copyright notice and this license. These can be
included either as stand-alone text files, human-readable headers or
in the appropriate machine-readable metadata fields within text or
binary files as long as those fields can be easily viewed by the user.

3) No Modified Version of the Font Software may use the Reserved Font
Name(s) unless explicit written permission is granted by the corresponding
Copyright Holder. This restriction only applies to the primary font name as
presented to the users.

4) The name(s) of the Copyright Holder(s) or the Author(s) of the Font
Software shall not be used to promote, endorse or advertise any
Modified Version, except to acknowledge the contribution(s) of the
Copyright Holder(s) and the Author(s) or with their explicit written
permission.

5) The Font Software, modified or unmodified, in part or in whole,
must be distributed entirely under this license, and must not be
distributed under any other license. The requirement for fonts to
remain under this license does not apply to any document created
using the Font Software.

TERMINATION
This license becomes null and void if any of the above conditions are
not met.

DISCLAIMER
THE FONT SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO ANY WARRANTIES OF
MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT
OF COPYRIGHT, PATENT, TRADEMARK, OR OTHER RIGHT. IN NO EVENT SHALL THE
COPYRIGHT HOLDER BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY,
INCLUDING ANY GENERAL, SPECIAL, INDIRECT, INCIDENTAL, OR CONSEQUENTIAL
DAMAGES, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
FROM, OUT OF THE USE OR INABILITY TO USE THE FONT SOFTWARE OR FROM
OTHER DEALINGS IN THE FONT SOFTWARE.

## Performance HUD (Hufflez's Linux build)

The performance HUD comes from the native Linux build of the title by Hufflez:

- `crates/pengvin-gpu/src/hud/font.bin` is that build's
  `native/host/gfx/perf_hud_font.bin`, unchanged;
- the layout, palette and statistics in `crates/pengvin-gpu/src/hud/` are a
  Rust port of its `native/host/gfx/perf_hud*` sources.

Hufflez shared the source on 2026-12-09 on the project's Discord server, as the
archives `gta-vi-linux-57ef5d039-part1-host-gfx.zip` and
`gta-vi-linux-57ef5d039-part2-rest.zip` (revision `57ef5d039`), writing that
they "wanted to open source my code so that you guys could pull whatever you
want from it". The archives name no public repository and carry no license file
for Hufflez's own code.

## Bounded loads (Hufflez's translator)

The straight-line shape of bounded title loads in
`crates/pengvin-shader/src/spirv/{salu,mem,addresses}.rs` (read every dword at an
address that cannot fault, then select what is in range) follows the
translator in the same archives (`spv_mem_impl.h`, `load_guarded_u32`;
`spv_mem_io.cpp`, `buf_load_partial_n`; `spv_mem_format.cpp`). No code
is copied. Used with Hufflez's permission.

## Inter

`crates/pengvin-gpu/src/hud/font.bin` holds glyphs of Inter rasterised as 8-bit
coverage atlases (source: <https://github.com/rsms/inter>, SIL OFL 1.1).
The license text is the SIL Open Font License 1.1 reproduced above under
"Cal Sans"; it applies to these glyphs with this copyright notice:

Copyright (c) 2016 The Inter Project Authors (https://github.com/rsms/inter)

## Inter and JetBrains Mono

`pengvin gui` embeds the Inter typeface (<https://github.com/rsms/inter>, release 4.1) and JetBrains Mono
(<https://github.com/JetBrains/JetBrainsMono>, release 2.304), both under the SIL Open Font License 1.1. Their
licence texts are next to the fonts, in `crates/pengvin-gui/assets/fonts/inter/OFL.txt` and
`crates/pengvin-gui/assets/fonts/jetbrains-mono/OFL.txt`.

## SDL game controller mappings

`config/gamecontrollerdb.txt` is the Linux lines of the community SDL game controller database
(<https://github.com/mdqinc/SDL_GameControllerDB>, `gamecontrollerdb.txt`, zlib), read by
`crates/pengvin-hle/src/modules/gameinput/sdl_map.rs` for pads on hid-generic. Its licence is at the head of the file.

Copyright (C) 1997-2025 Sam Lantinga <slouken@libsdl.org>

`crates/pengvin-hle/src/modules/gameinput/sdl_map.rs` also carries the vendor and product ids SDL's controller list
(`src/joystick/controller_list.h`, <https://github.com/libsdl-org/SDL>, zlib) types as PlayStation controllers, for
those pads' prompts; its numbering of a Linux pad's buttons, hats and axes follows SDL's
`src/joystick/linux/SDL_sysjoystick.c`.

Copyright (C) Valve Corporation
