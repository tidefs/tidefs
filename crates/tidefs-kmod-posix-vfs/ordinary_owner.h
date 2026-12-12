/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
/* Kernel ownership for a clean ordinary singleton Pool. */
#define TIDEFS_ORDINARY_OWNER_MAX 16
#define TIDEFS_ORDINARY_POOL_NAME 64

struct tidefs_ordinary_owner_request {
	__s32 member;
	__u32 reserved;
	char name[TIDEFS_ORDINARY_POOL_NAME];
};

/* Fixed-size compat-neutral requests. Export requires member == -1. */
#define TIDEFS_ORDINARY_IMPORT_RO _IOW('T', 0x70, struct tidefs_ordinary_owner_request)
#define TIDEFS_ORDINARY_EXPORT _IOW('T', 0x71, struct tidefs_ordinary_owner_request)
#define TIDEFS_ORDINARY_IMPORT_RW _IOW('T', 0x72, struct tidefs_ordinary_owner_request)

int tidefs_ordinary_claim_pool(struct file *input, const char *name, size_t len, bool writable, void **out);
void tidefs_ordinary_release_pool(void *member);
int tidefs_ordinary_open_owned(const void *member, void *owner, const char *name,
			       size_t len, const u8 *key, bool writable, void **out);
void tidefs_ordinary_owner_release(void *owner);
void tidefs_ordinary_owner_require_recovery(void *owner);

struct tidefs_ordinary_owner {
	struct work_struct work;
	struct list_head list;
	struct file *input;
	const struct cred *cred;
	void *member;
	void *prepared;
	unsigned int users;
	bool writable;
	bool needs_recovery;
	int result;
	char name[TIDEFS_ORDINARY_POOL_NAME];
};

static LIST_HEAD(tidefs_ordinary_owners);
static DEFINE_MUTEX(tidefs_ordinary_owners_mutex);
static unsigned int tidefs_ordinary_owners_count;

static struct tidefs_ordinary_owner *tidefs_ordinary_owner_find(const char *name, size_t len)
{
	struct tidefs_ordinary_owner *owner;

	lockdep_assert_held(&tidefs_ordinary_owners_mutex);
	list_for_each_entry(owner, &tidefs_ordinary_owners, list)
		if (strlen(owner->name) == len && !memcmp(owner->name, name, len))
			return owner;
	return NULL;
}

static struct tidefs_ordinary_owner *tidefs_ordinary_owner_take(const char *target, bool writable)
{
	const char *slash = strchr(target, '/');
	struct tidefs_ordinary_owner *owner;

	if (!slash || slash == target || !slash[1])
		return ERR_PTR(-EINVAL);
	mutex_lock(&tidefs_ordinary_owners_mutex);
	owner = tidefs_ordinary_owner_find(target, slash - target);
	if (!owner || !owner->member)
		owner = ERR_PTR(-ENODEV);
	else if (writable && !owner->writable)
		owner = ERR_PTR(-EROFS);
	else if (owner->needs_recovery)
		owner = ERR_PTR(-EUCLEAN);
	else if (owner->writable && owner->users)
		owner = ERR_PTR(-EBUSY);
	else if (owner->users == UINT_MAX)
		owner = ERR_PTR(-EOVERFLOW);
	else
		owner->users++;
	mutex_unlock(&tidefs_ordinary_owners_mutex);
	return owner;
}

void tidefs_ordinary_owner_release(void *token)
{
	struct tidefs_ordinary_owner *owner = token;

	mutex_lock(&tidefs_ordinary_owners_mutex);
	owner->users--;
	mutex_unlock(&tidefs_ordinary_owners_mutex);
}

void tidefs_ordinary_owner_require_recovery(void *token)
{
	struct tidefs_ordinary_owner *owner = token;

	mutex_lock(&tidefs_ordinary_owners_mutex);
	owner->needs_recovery = true;
	mutex_unlock(&tidefs_ordinary_owners_mutex);
}

static void tidefs_ordinary_pool_import_run(struct work_struct *work)
{
	struct tidefs_ordinary_owner *owner = container_of(work, struct tidefs_ordinary_owner, work);
	const struct cred *old = override_creds(owner->cred);
	void *member = NULL;

	owner->result = tidefs_ordinary_claim_pool(owner->input, owner->name, strlen(owner->name),
						   owner->writable, &member);
	revert_creds(old);
	/* The import caller publishes member after flush_work, under the lock. */
	owner->prepared = member;
}

static long tidefs_ordinary_pool_import(const struct tidefs_ordinary_owner_request *request,
					bool writable)
{
	struct tidefs_ordinary_owner *owner;
	struct file *file;
	int rc;

	file = fget(request->member);
	if (!file)
		return -EBADF;
	owner = kzalloc(sizeof(*owner), GFP_KERNEL);
	if (!owner) {
		fput(file);
		return -ENOMEM;
	}
	strscpy(owner->name, request->name);
	owner->writable = writable;
	mutex_lock(&tidefs_ordinary_owners_mutex);
	if (tidefs_ordinary_owner_find(owner->name, strlen(owner->name)))
		rc = -EBUSY;
	else if (tidefs_ordinary_owners_count >= TIDEFS_ORDINARY_OWNER_MAX)
		rc = -ENOSPC;
	else {
		list_add(&owner->list, &tidefs_ordinary_owners);
		tidefs_ordinary_owners_count++;
		rc = 0;
	}
	mutex_unlock(&tidefs_ordinary_owners_mutex);
	if (rc)
		goto out;
	owner->input = file;
	owner->cred = get_current_cred();
	INIT_WORK(&owner->work, tidefs_ordinary_pool_import_run);
	schedule_work(&owner->work);
	flush_work(&owner->work);
	put_cred(owner->cred);
	owner->cred = NULL;
	owner->input = NULL;
	mutex_lock(&tidefs_ordinary_owners_mutex);
	rc = owner->result;
	if (!rc) {
		owner->member = owner->prepared;
		owner->prepared = NULL;
		/* The open control file already pins the module across admission. */
		__module_get(THIS_MODULE);
	} else {
		list_del(&owner->list);
		tidefs_ordinary_owners_count--;
	}
	mutex_unlock(&tidefs_ordinary_owners_mutex);
out:
	fput(file);
	if (rc)
		kfree(owner);
	return rc;
}

static long tidefs_ordinary_pool_export(const char *name)
{
	struct tidefs_ordinary_owner *owner;
	long rc;

	mutex_lock(&tidefs_ordinary_owners_mutex);
	owner = tidefs_ordinary_owner_find(name, strlen(name));
	if (!owner)
		rc = -ENODEV;
	else if (!owner->member || owner->users)
		rc = -EBUSY;
	else {
		/* No new mount can borrow this member once export starts. */
		tidefs_ordinary_release_pool(owner->member);
		list_del(&owner->list);
		tidefs_ordinary_owners_count--;
		rc = 0;
	}
	mutex_unlock(&tidefs_ordinary_owners_mutex);
	if (!rc) {
		kfree(owner);
		module_put(THIS_MODULE);
	}
	return rc;
}

static long tidefs_ordinary_control_ioctl(struct file *file, unsigned int command, unsigned long arg)
{
	struct tidefs_ordinary_owner_request request;
	size_t len;

	if (!capable(CAP_SYS_ADMIN))
		return -EPERM;
	if (command != TIDEFS_ORDINARY_IMPORT_RO && command != TIDEFS_ORDINARY_IMPORT_RW &&
	    command != TIDEFS_ORDINARY_EXPORT)
		return -ENOTTY;
	if (copy_from_user(&request, (void __user *)arg, sizeof(request)))
		return -EFAULT;
	len = strnlen(request.name, sizeof(request.name));
	if (!len || len == sizeof(request.name) || request.reserved || strchr(request.name, '/') ||
	    memchr_inv(request.name + len, 0, sizeof(request.name) - len))
		return -EINVAL;
	if (command != TIDEFS_ORDINARY_EXPORT)
		return request.member < 0 ? -EINVAL :
			tidefs_ordinary_pool_import(&request, command == TIDEFS_ORDINARY_IMPORT_RW);
	return request.member != -1 ? -EINVAL : tidefs_ordinary_pool_export(request.name);
}

static const struct file_operations tidefs_ordinary_control_ops = {
	.owner = THIS_MODULE,
	.unlocked_ioctl = tidefs_ordinary_control_ioctl,
#ifdef CONFIG_COMPAT
	.compat_ioctl = compat_ptr_ioctl,
#endif
};

static struct miscdevice tidefs_ordinary_control = {
	.minor = MISC_DYNAMIC_MINOR,
	.name = "tidefs-pool-control",
	.fops = &tidefs_ordinary_control_ops,
	.mode = 0600,
};
