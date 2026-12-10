#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Print the instrumentation patch for a separate, diagnostic native VFS module."""
import argparse
import difflib
from pathlib import Path
import sys

p = Path('crates/tidefs-kmod-posix-vfs/canonical_mount.h')


def replace(text, old, new):
    if text.count(old) != 1:
        raise ValueError(f'not one instrumentation site: {old}')
    return text.replace(old, new)


def instrument(s):
    s = replace(s, '#include <linux/pagemap.h>', '''#include <linux/pagemap.h>
#include <linux/ktime.h>
#include <linux/sched/cputime.h>''')
    s = replace(s, 'struct tc_mount {', '''struct tc_profile {
	struct task_struct *task;
	u64 start, end, cpu, read_ns, put_ns, sync_ns[3];
	unsigned int reads, puts, syncs;
};
struct tc_mount {
	struct tc_profile profile;''')
    s = replace(s, 'int tc_put(void *ctx, u64 offset, const u8 *sector)\n{', '''static struct tc_profile *tc_profile(struct tc_mount *m)
{
	return READ_ONCE(m->profile.task) == current ? &m->profile : NULL;
}

static u64 tc_profile_cpu(void)
{
	u64 user, system;

	task_cputime_adjusted(current, &user, &system);
	return user + system;
}

int tc_put(void *ctx, u64 offset, const u8 *sector)
{''')
    s = replace(s, '\tloff_t pos = offset;', '''	loff_t pos = offset;
	struct tc_profile *p = tc_profile(m);
	u64 start;
	int result;''')
    s = replace(s, '\treturn kernel_write(m->member, sector, 4096, &pos) == 4096 ? 0 : -EIO;', '''	start = p ? ktime_get_ns() : 0;
	result = kernel_write(m->member, sector, 4096, &pos) == 4096 ? 0 : -EIO;
	if (p) {
		p->put_ns += ktime_get_ns() - start;
		p->puts++;
	}
	return result;''')
    s = replace(s, '\treturn vfs_fsync(m->member, 1);', '''	struct tc_profile *p = tc_profile(m);
	u64 start = p ? ktime_get_ns() : 0;
	int result = vfs_fsync(m->member, 1);

	if (p && p->syncs++ < ARRAY_SIZE(p->sync_ns))
		p->sync_ns[p->syncs - 1] = ktime_get_ns() - start;
	return result;''')
    s = replace(s, '\tstruct tc_updated updated;\n\tint err;', '''	struct tc_updated updated;
	int err;
	u64 dispatch;''')
    s = replace(s, '\tif (job->argument)\n\t\tjob->err =', '''	if (job->file && job->bytes) {
		m->profile.start = ktime_get_ns();
		m->profile.cpu = tc_profile_cpu();
		WRITE_ONCE(m->profile.task, current);
	}
	if (job->argument)
		job->err =''')
    s = replace(s, '\trevert_creds(old);\n\tmemalloc_nofs_restore(nofs);', '''	if (tc_profile(m)) {
		WRITE_ONCE(m->profile.task, NULL);
		m->profile.cpu = tc_profile_cpu() - m->profile.cpu;
		m->profile.end = ktime_get_ns();
	}
	revert_creds(old);
	memalloc_nofs_restore(nofs);''')
    s = replace(s, '''	INIT_WORK_ONSTACK(&job->work, tc_work);
	schedule_work(&job->work);
	flush_work(&job->work);
	destroy_work_on_stack(&job->work);''', '''	struct tc_profile *p = &job->m->profile;
	u64 resume;

	*p = (struct tc_profile){};
	INIT_WORK_ONSTACK(&job->work, tc_work);
	job->dispatch = ktime_get_ns();
	schedule_work(&job->work);
	flush_work(&job->work);
	resume = ktime_get_ns();
	destroy_work_on_stack(&job->work);
	if (p->end && !job->err)
		trace_printk("NFW:profile %llu %llu %llu %llu %u %llu %u %llu %u %llu %llu %llu\\n",
			     p->start - job->dispatch, p->end - p->start, p->cpu,
			     resume - p->end, p->reads, p->read_ns, p->puts,
			     p->put_ns, p->syncs, p->sync_ns[0],
			     p->sync_ns[1], p->sync_ns[2]);''')
    s = replace(s, '''	loff_t pos;

	if (m->capacity < 4096''', '''	loff_t pos;
	struct tc_profile *p = tc_profile(m);
	u64 start;
	int result;

	if (m->capacity < 4096''')
    return replace(s, '\treturn kernel_read(m->member, sector, 4096, &pos) == 4096 ? 0 : -EIO;', '''	start = p ? ktime_get_ns() : 0;
	result = kernel_read(m->member, sector, 4096, &pos) == 4096 ? 0 : -EIO;
	if (p) {
		p->read_ns += ktime_get_ns() - start;
		p->reads++;
	}
	return result;''')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('source', type=Path, help='root of the unmodified TideFS sources')
    old = (parser.parse_args().source / p).read_text()
    sys.stdout.writelines(difflib.unified_diff(old.splitlines(keepends=True),
                                              instrument(old).splitlines(keepends=True),
                                              fromfile=f'a/{p}', tofile=f'b/{p}'))
