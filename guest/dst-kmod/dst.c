// SPDX-License-Identifier: GPL-2.0
/*
 * dst: the guest's channel to the detvm monitor, as the character device /dev/dst.
 *
 * The monitor listens on three I/O ports (the "DST port"). Port I/O needs privilege, so an
 * ordinary program cannot reach them. This module can, and offers them to every program
 * as a file:
 *
 *   write(fd, bytes, n)   bytes[0] is a command, the rest is its message. The module hands
 *                         the message and then the command to the monitor, and keeps the
 *                         monitor's reply for this open file.
 *   read(fd, bytes, n)    The reply to this file's last command, once.
 *
 * The commands and what the monitor does with them are in detvm's
 * crates/detvm-devices/src/dst.rs. This module does not look at them: it carries bytes.
 *
 * Everything a program says through this file reaches the monitor at an instruction the
 * guest chose, so it is as deterministic as the guest.
 */

#include <linux/fs.h>
#include <linux/io.h>
#include <linux/ioport.h>
#include <linux/miscdevice.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/slab.h>
#include <linux/uaccess.h>

/* Out: one more byte of the message. In: the next byte of the reply. */
#define DST_DATA 0xd50
/* Out: the command, which takes the message gathered so far. In: DST_MAGIC. */
#define DST_COMMAND 0xd51
/* In: how many bytes of reply are waiting. */
#define DST_REPLY_LEN 0xd52
#define DST_PORTS 4

#define DST_MAGIC 0xd5
#define DST_MAX_MESSAGE 4096
#define DST_MAX_REPLY 64

/* What one open file remembers: the reply to its last command. */
struct dst_file {
	u8 reply[DST_MAX_REPLY];
	size_t reply_len;
};

/* One message at a time: two programs' bytes must not mix on the port. */
static DEFINE_MUTEX(dst_lock);
static u8 dst_message[DST_MAX_MESSAGE + 1];

static int dst_open(struct inode *inode, struct file *file)
{
	struct dst_file *state = kzalloc(sizeof(*state), GFP_KERNEL);

	if (!state)
		return -ENOMEM;
	file->private_data = state;
	return 0;
}

static int dst_release(struct inode *inode, struct file *file)
{
	kfree(file->private_data);
	return 0;
}

static ssize_t dst_write(struct file *file, const char __user *buf, size_t count,
			 loff_t *ppos)
{
	struct dst_file *state = file->private_data;
	size_t reply_len;

	if (count == 0 || count > sizeof(dst_message))
		return -EINVAL;

	mutex_lock(&dst_lock);
	if (copy_from_user(dst_message, buf, count)) {
		mutex_unlock(&dst_lock);
		return -EFAULT;
	}
	if (count > 1)
		outsb(DST_DATA, dst_message + 1, count - 1);
	outb(dst_message[0], DST_COMMAND);

	reply_len = inb(DST_REPLY_LEN);
	if (reply_len > DST_MAX_REPLY)
		reply_len = DST_MAX_REPLY;
	if (reply_len)
		insb(DST_DATA, state->reply, reply_len);
	state->reply_len = reply_len;
	mutex_unlock(&dst_lock);

	return count;
}

static ssize_t dst_read(struct file *file, char __user *buf, size_t count, loff_t *ppos)
{
	struct dst_file *state = file->private_data;
	size_t len;

	mutex_lock(&dst_lock);
	len = min(count, state->reply_len);
	if (len && copy_to_user(buf, state->reply, len)) {
		mutex_unlock(&dst_lock);
		return -EFAULT;
	}
	state->reply_len = 0;
	mutex_unlock(&dst_lock);

	return len;
}

static const struct file_operations dst_fops = {
	.owner = THIS_MODULE,
	.open = dst_open,
	.release = dst_release,
	.write = dst_write,
	.read = dst_read,
	.llseek = noop_llseek,
};

static struct miscdevice dst_device = {
	.minor = MISC_DYNAMIC_MINOR,
	.name = "dst",
	.fops = &dst_fops,
	/* Every program may speak to the monitor: that is what the device is for. */
	.mode = 0666,
};

static int __init dst_init(void)
{
	int ret;

	if (!request_region(DST_DATA, DST_PORTS, "dst"))
		return -EBUSY;
	/* On a machine without the port nothing drives the bus, and the read gives 0xff. */
	if (inb(DST_COMMAND) != DST_MAGIC) {
		release_region(DST_DATA, DST_PORTS);
		return -ENODEV;
	}
	ret = misc_register(&dst_device);
	if (ret)
		release_region(DST_DATA, DST_PORTS);
	return ret;
}

static void __exit dst_exit(void)
{
	misc_deregister(&dst_device);
	release_region(DST_DATA, DST_PORTS);
}

module_init(dst_init);
module_exit(dst_exit);

MODULE_LICENSE("GPL");
MODULE_DESCRIPTION("The guest's channel to the detvm monitor");
