#include <linux/types.h>
#include <linux/bpf.h>
#include <bpf/bpf_helpers.h>
#include <bpf/bpf_tracing.h>
#include <bpf/bpf_core_read.h>

typedef __u8 u8;
typedef __u32 u32;
typedef __u64 u64;
typedef __s64 s64;

char LICENSE[] SEC("license") = "GPL";

struct task_struct {
   int pid;
   int tgid;
} __attribute__((preserve_access_index));

enum { WAKE = 1, SYSCALL = 2, JOB = 3, MOVE = 4, PTES = 5, RECLAIM = 6 };

struct head {
   u32 kind;
   u32 tid;
   u64 t;
};

struct wake {
   struct head head;
   u32 waker;
   u32 waker_tgid;
};

struct syscall {
   struct head head;
   u64 number;
   u64 took;
   u64 arg;
   s64 result;
};

struct job {
   struct head head;
   u64 context;
   u64 seqno;
   u64 queued;
   u64 ran;
   u64 done;
   char ring[16];
   u64 ioctl;
};

struct move {
   struct head head;
   u64 bytes;
   u64 buffer;
   u32 from;
   u32 to;
   u32 tgid;
   u32 pad;
};

struct ptes {
   struct head head;
   u64 start;
   u64 end;
   u64 flags;
   u64 entries;
};

struct reclaim {
   struct head head;
   u64 took;
   u64 pages;
};

struct entered {
   u64 at;
   u64 number;
   u64 arg;
};

struct key {
   u64 context;
   u64 seqno;
};

struct queued {
   u64 queued;
   u64 ran;
   u64 ioctl;
   u32 tid;
   u32 pad;
   char ring[16];
};

struct {
   __uint(type, BPF_MAP_TYPE_ARRAY);
   __uint(max_entries, 1);
   __type(key, u32);
   __type(value, u32);
} target SEC(".maps");

struct {
   __uint(type, BPF_MAP_TYPE_RINGBUF);
   __uint(max_entries, 64 << 20);
} events SEC(".maps");

struct {
   __uint(type, BPF_MAP_TYPE_HASH);
   __uint(max_entries, 65536);
   __type(key, u32);
   __type(value, struct entered);
} syscalls SEC(".maps");

struct {
   __uint(type, BPF_MAP_TYPE_HASH);
   __uint(max_entries, 65536);
   __type(key, struct key);
   __type(value, struct queued);
} jobs SEC(".maps");

struct {
   __uint(type, BPF_MAP_TYPE_HASH);
   __uint(max_entries, 65536);
   __type(key, u32);
   __type(value, u64);
} reclaims SEC(".maps");

static __always_inline u32
wanted(void)
{
   u32 zero = 0;
   u32 *tgid = bpf_map_lookup_elem(&target, &zero);
   return tgid ? *tgid : 0;
}

static __always_inline int
ours(void)
{
   u32 tgid = wanted();
   return tgid && (bpf_get_current_pid_tgid() >> 32) == tgid;
}

SEC("tp_btf/sched_waking")
int BPF_PROG(waking, struct task_struct *p)
{
   u32 tgid = wanted();
   if (!tgid || BPF_CORE_READ(p, tgid) != (int)tgid)
      return 0;
   struct wake *out = bpf_ringbuf_reserve(&events, sizeof(*out), 0);
   if (!out)
      return 0;
   u64 current = bpf_get_current_pid_tgid();
   out->head.kind = WAKE;
   out->head.tid = BPF_CORE_READ(p, pid);
   out->head.t = bpf_ktime_get_ns();
   out->waker = (u32)current;
   out->waker_tgid = current >> 32;
   bpf_ringbuf_submit(out, 0);
   return 0;
}

struct pt_regs {
   unsigned long si;
   unsigned long di;
} __attribute__((preserve_access_index));

enum { JOB_FENCE, JOB_SCHED, FENCE_CONTEXT, FENCE_SEQNO, SCHED_NAME, BO_SIZE, OFFSETS };

struct {
   __uint(type, BPF_MAP_TYPE_ARRAY);
   __uint(max_entries, OFFSETS);
   __type(key, u32);
   __type(value, u64);
} offsets SEC(".maps");

static __always_inline u64
field(const void *from, u32 which)
{
   u64 *offset = bpf_map_lookup_elem(&offsets, &which);
   u64 value = 0;
   if (!from || !offset || *offset == ~0ull)
      return 0;
   bpf_probe_read_kernel(&value, sizeof(value), (const char *)from + *offset);
   return value;
}

SEC("raw_tp/sys_enter")
int BPF_PROG(sys_enter, struct pt_regs *regs, long id)
{
   if (!ours())
      return 0;
   u32 tid = (u32)bpf_get_current_pid_tgid();
   struct entered entered = {
      .at = bpf_ktime_get_ns(),
      .number = id,
      .arg = id == 16 ? BPF_CORE_READ(regs, si) : BPF_CORE_READ(regs, di),
   };
   bpf_map_update_elem(&syscalls, &tid, &entered, BPF_ANY);
   return 0;
}

SEC("raw_tp/sys_exit")
int BPF_PROG(sys_exit, struct pt_regs *regs, long ret)
{
   if (!ours())
      return 0;
   u32 tid = (u32)bpf_get_current_pid_tgid();
   struct entered *entered = bpf_map_lookup_elem(&syscalls, &tid);
   if (!entered)
      return 0;
   u64 now = bpf_ktime_get_ns();
   struct syscall *out = bpf_ringbuf_reserve(&events, sizeof(*out), 0);
   if (out) {
      out->head.kind = SYSCALL;
      out->head.tid = tid;
      out->head.t = entered->at;
      out->number = entered->number;
      out->took = now - entered->at;
      out->arg = entered->arg;
      out->result = ret;
      bpf_ringbuf_submit(out, 0);
   }
   bpf_map_delete_elem(&syscalls, &tid);
   return 0;
}

static __always_inline struct key
job_key(const void *job)
{
   const void *fence = (const void *)field(job, JOB_FENCE);
   struct key key = {.context = field(fence, FENCE_CONTEXT), .seqno = field(fence, FENCE_SEQNO)};
   return key;
}

SEC("raw_tp/drm_sched_job_queue")
int BPF_PROG(job_queue, void *job)
{
   if (!ours())
      return 0;
   struct key key = job_key(job);
   u32 tid = (u32)bpf_get_current_pid_tgid();
   struct queued queued = {.queued = bpf_ktime_get_ns(), .tid = tid};
   struct entered *inside = bpf_map_lookup_elem(&syscalls, &tid);
   if (inside && inside->number == 16)
      queued.ioctl = inside->arg;
   const char *name = (const char *)field((const void *)field(job, JOB_SCHED), SCHED_NAME);
   bpf_probe_read_kernel_str(queued.ring, sizeof(queued.ring), name);
   bpf_map_update_elem(&jobs, &key, &queued, BPF_ANY);
   return 0;
}

SEC("raw_tp/drm_sched_job_run")
int BPF_PROG(job_run, void *job)
{
   struct key key = job_key(job);
   struct queued *queued = bpf_map_lookup_elem(&jobs, &key);
   if (queued)
      queued->ran = bpf_ktime_get_ns();
   return 0;
}

SEC("raw_tp/drm_sched_job_done")
int BPF_PROG(job_done, void *fence)
{
   struct key key = {.context = field(fence, FENCE_CONTEXT), .seqno = field(fence, FENCE_SEQNO)};
   struct queued *queued = bpf_map_lookup_elem(&jobs, &key);
   if (!queued)
      return 0;
   struct job *out = bpf_ringbuf_reserve(&events, sizeof(*out), 0);
   if (out) {
      out->head.kind = JOB;
      out->head.tid = queued->tid;
      out->head.t = queued->queued;
      out->context = key.context;
      out->seqno = key.seqno;
      out->queued = queued->queued;
      out->ran = queued->ran;
      out->done = bpf_ktime_get_ns();
      __builtin_memcpy(out->ring, queued->ring, sizeof(out->ring));
      out->ioctl = queued->ioctl;
      bpf_ringbuf_submit(out, 0);
   }
   bpf_map_delete_elem(&jobs, &key);
   return 0;
}

SEC("raw_tp/amdgpu_bo_move")
int BPF_PROG(bo_move, void *bo, u32 new_placement, u32 old_placement)
{
   struct move *out = bpf_ringbuf_reserve(&events, sizeof(*out), 0);
   if (!out)
      return 0;
   u64 current = bpf_get_current_pid_tgid();
   out->head.kind = MOVE;
   out->head.tid = (u32)current;
   out->head.t = bpf_ktime_get_ns();
   out->bytes = field(bo, BO_SIZE);
   out->buffer = (u64)bo;
   out->from = old_placement;
   out->to = new_placement;
   out->tgid = current >> 32;
   out->pad = 0;
   bpf_ringbuf_submit(out, 0);
   return 0;
}

SEC("raw_tp/amdgpu_vm_update_ptes")
int BPF_PROG(update_ptes, void *params, u64 start, u64 end, unsigned int nptes, u64 dst, u64 incr, u64 flags, int pid)
{
   u32 tgid = wanted();
   if (!tgid || pid != (int)tgid)
      return 0;
   struct ptes *out = bpf_ringbuf_reserve(&events, sizeof(*out), 0);
   if (!out)
      return 0;
   out->head.kind = PTES;
   out->head.tid = (u32)bpf_get_current_pid_tgid();
   out->head.t = bpf_ktime_get_ns();
   out->start = start;
   out->end = end;
   out->flags = flags;
   out->entries = nptes;
   bpf_ringbuf_submit(out, 0);
   return 0;
}

SEC("raw_tp/mm_vmscan_direct_reclaim_begin")
int BPF_PROG(reclaim_begin)
{
   if (!ours())
      return 0;
   u32 tid = (u32)bpf_get_current_pid_tgid();
   u64 now = bpf_ktime_get_ns();
   bpf_map_update_elem(&reclaims, &tid, &now, BPF_ANY);
   return 0;
}

SEC("raw_tp/mm_vmscan_direct_reclaim_end")
int BPF_PROG(reclaim_end, unsigned long nr_reclaimed)
{
   if (!ours())
      return 0;
   u32 tid = (u32)bpf_get_current_pid_tgid();
   u64 *began = bpf_map_lookup_elem(&reclaims, &tid);
   if (!began)
      return 0;
   struct reclaim *out = bpf_ringbuf_reserve(&events, sizeof(*out), 0);
   if (out) {
      out->head.kind = RECLAIM;
      out->head.tid = tid;
      out->head.t = *began;
      out->took = bpf_ktime_get_ns() - *began;
      out->pages = nr_reclaimed;
      bpf_ringbuf_submit(out, 0);
   }
   bpf_map_delete_elem(&reclaims, &tid);
   return 0;
}

struct seq_file;

struct bpf_iter_meta {
   struct seq_file *seq;
} __attribute__((preserve_access_index));

struct kallsym_iter {
   u64 value;
   char type;
   char name[512];
   char module_name[56];
} __attribute__((preserve_access_index));

struct bpf_iter__ksym {
   struct bpf_iter_meta *meta;
   struct kallsym_iter *ksym;
} __attribute__((preserve_access_index));

SEC("iter/ksym")
int symbols(struct bpf_iter__ksym *ctx)
{
   struct kallsym_iter *iter = ctx->ksym;
   if (!iter)
      return 0;
   char type = iter->type | 0x20;
   if (type != 't' && type != 'w')
      return 0;
   BPF_SEQ_PRINTF(ctx->meta->seq, "%llx %s %s\n", iter->value, iter->name, iter->module_name);
   return 0;
}
