#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Extend the diagnostic native VFS module with per-inspection timing."""
import argparse
import difflib
import runpy
from pathlib import Path
import sys

ap = argparse.ArgumentParser()
ap.add_argument('source', type=Path)
base = ap.parse_args().source
legacy = runpy.run_path(str(Path(__file__).with_name('profile-module.py')))
r = legacy['replace']


def emit(path, transform):
    before = (base / path).read_text()
    after = transform(before)
    sys.stdout.writelines(difflib.unified_diff(before.splitlines(keepends=True),
        after.splitlines(keepends=True), fromfile=f'a/{path}', tofile=f'b/{path}'))


def mount(s):
    s = legacy['instrument'](s)
    s = r(s, 'struct tc_profile {', '''struct tc_graph_profile {
    u64 wall, read, memo, digest;
    unsigned int reads, inputs, misses;
};
struct tc_profile {
    unsigned int stage;
    u64 stage_start;
    struct tc_graph_profile graph[4];''')
    s = r(s, 'static u64 tc_profile_cpu(void)', '''void tc_graph_mark(void *ctx, unsigned int next);
u64 tc_hash_begin(void);
void tc_hash_end(void *ctx, u64 from, int missed);

void tc_graph_mark(void *ctx, unsigned int next)
{
    struct tc_profile *p = tc_profile(ctx);
    u64 now;

    if (!p)
        return;
    now = ktime_get_ns();
    if (p->stage)
        p->graph[p->stage].wall += now - p->stage_start;
    p->stage = next;
    p->stage_start = now;
}

u64 tc_hash_begin(void)
{
    return ktime_get_ns();
}

void tc_hash_end(void *ctx, u64 from, int missed)
{
    struct tc_profile *p = tc_profile(ctx);
    struct tc_graph_profile *g;
    u64 elapsed;

    if (!p)
        return;
    elapsed = ktime_get_ns() - from;
    g = &p->graph[p->stage];
    if (missed) {
        g->misses++;
        g->digest += elapsed;
    } else {
        g->inputs++;
        g->memo += elapsed;
    }
}

static u64 tc_profile_cpu(void)''')
    s = r(s, 'struct tc_profile *p = &job->m->profile;\n\tu64 resume;',
          'struct tc_profile *p = &job->m->profile;\n\tu64 resume;\n\tunsigned int stage;')
    s = r(s, '\t\t\t     p->sync_ns[1], p->sync_ns[2]);', '''\t\t\t     p->sync_ns[1], p->sync_ns[2]);
	if (p->end && !job->err) {
		for (stage = 0; stage < ARRAY_SIZE(p->graph); stage++) {
			struct tc_graph_profile *g = &p->graph[stage];
			trace_printk("NFW:graph %u %llu %u %llu %u %llu %u %llu\\n",
						stage, g->wall, g->reads, g->read,
						g->inputs, g->memo, g->misses, g->digest);
		}
	}''')
    s = r(s, '''\t\tp->read_ns += ktime_get_ns() - start;
\t\tp->reads++;''','''\t\tu64 delta = ktime_get_ns() - start;

\t\tp->read_ns += delta;
\t\tp->reads++;
\t\tp->graph[p->stage].reads++;
\t\tp->graph[p->stage].read += delta;''')
    return s


def write(s):
    s = r(s, 'unsafe extern "C" {', '''unsafe extern "C" {
    fn tc_graph_mark(ctx: *mut c_void, stage: u32);
    fn tc_hash_begin() -> u64;
    fn tc_hash_end(ctx: *mut c_void, start: u64, miss: c_int);''')
    s = r(s, 'impl ExclusiveMember for Port {', '''impl ExclusiveMember for Port {
    fn profile_namespace(&self, stage: u32) {
        unsafe { tc_graph_mark(self.0.as_ptr(), stage) };
    }''')
    s = r(s, '    memo: Option<KVVec<u8>>,',
          '    memo: Option<KVVec<u8>>,\n    profile_ctx: NonNull<c_void>,')
    s = r(s, 'KBox::new(State { mem, owner, memo }, GFP_KERNEL)', '''KBox::new(State {
            mem, owner, memo, profile_ctx: NonNull::new(ctx).ok_or(code::EINVAL)?,
        }, GFP_KERNEL)''')
    return r(s, '''    let digest = |fresh: &[u8]| {
        memo.borrow_mut()
            .hash(fresh, |bytes| *crate::blake3::hash_sector_with_zero_chunks(bytes).as_bytes())
    };''', '''    let ctx = state.profile_ctx.as_ptr();
    let digest = |fresh: &[u8]| {
        let whole = unsafe { tc_hash_begin() };
        let result = memo.borrow_mut().hash(fresh, |bytes| {
            let start = unsafe { tc_hash_begin() };
            let result = *crate::blake3::hash_sector_with_zero_chunks(bytes).as_bytes();
            unsafe { tc_hash_end(ctx, start, 1) };
            result
        });
        unsafe { tc_hash_end(ctx, whole, 0) };
        result
    };''')


def namespace(s):
    # Use exact function-local anchors, avoiding adjacent admissions/repairs.
    a, rest = s.split('    fn stage_edit(', 1)
    b, tail = rest.split('    fn ', 1)
    b = r(b, '        let old = inspect_namespace(',
          '        self.port.profile_namespace(1);\n        let old = inspect_namespace(')
    b = r(b, '        )?;\n        let View::Filesystem(fs) = old.view else {',
          '        );\n        self.port.profile_namespace(0);\n        let old = old?;\n        let View::Filesystem(fs) = old.view else {')
    c, e = tail.split('    fn commit_namespace(', 1)
    e = r(e, '        let predicted = inspect_namespace(',
          '        self.port.profile_namespace(2);\n        let predicted = inspect_namespace(')
    e = r(e, '        )?;\n        if !exact(&predicted) {',
          '        );\n        self.port.profile_namespace(0);\n        if !exact(&predicted?) {')
    e = r(e, '        let after = inspect_namespace(',
          '        self.port.profile_namespace(3);\n        let after = inspect_namespace(')
    e = r(e, '        )\n        .map_err(|_| OpenError::Unverified)?;',
          '        );\n        self.port.profile_namespace(0);\n        let after = after.map_err(|_| OpenError::Unverified)?;')
    return a + '    fn stage_edit(' + b + '    fn ' + c + '    fn commit_namespace(' + e


emit('crates/tidefs-kmod-posix-vfs/canonical_mount.h', mount)
emit('crates/tidefs-kmod-posix-vfs/canonical_write.rs', write)
emit('crates/tidefs-canonical-frame/src/fs_graph/clean_writer.rs', lambda s: r(s,
     'pub trait ExclusiveMember {', 'pub trait ExclusiveMember {\n    fn profile_namespace(&self, _stage: u32) {}'))
emit('crates/tidefs-canonical-frame/src/fs_graph/namespace_writer.rs', namespace)
