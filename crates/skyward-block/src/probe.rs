//! What a partition holds now: the filesystem on it, which need not be the
//! one the phone's own table names for it. blkid names the filesystems it
//! knows; erofs, which the ramdisk's blkid does not know, is read by the
//! erofs tools the ramdisk carries.

use crate::tools;
use anyhow::Result;
use std::path::Path;

/// blkid is one of the commands in the ramdisk's box of them, which takes
/// the name of the one to run as its first argument. On a modern Android
/// that box is toybox; on cancro's generation it is busybox, which dispatches
/// on argv[0] too and carries the blkid applet. The busybox name is used
/// directly so that a recovery whose "toybox" is only a symlink to busybox
/// still works: invoking that symlink as argv[0] makes busybox look for a
/// toybox applet and fail with "applet not found".
const BOX: &str = "busybox";
const BLKID: &str = "blkid";

/// What reads an erofs superblock, ending well only on one.
const DUMP_EROFS: &str = "dump.erofs";
const EROFS: &str = "erofs";

/// The filesystem on `device`; none where it holds nothing known, which is
/// how a partition reads after it has been discarded.
pub fn filesystem(device: &Path) -> Result<Option<String>> {
    let path = tools::path(device)?;
    let ran = tools::find(BOX)?.run(&[BLKID.to_string(), path.clone()])?;
    if let Some(named) = named(&ran.said) {
        return Ok(Some(named));
    }
    // The erofs reader only the installed system has. Where it is out of
    // reach -- no system mounted, or one without the reader -- blkid's
    // answer stands, however little it knows: the partition is read as
    // holding nothing rather than the asking of tools failing the whole
    // look, which read a discarded partition as an error.
    match tools::find(DUMP_EROFS) {
        Ok(tool) => {
            let erofs = tool.run(&[path])?;
            Ok((erofs.status == 0).then(|| EROFS.to_string()))
        }
        Err(_) => Ok(None),
    }
}

/// The filesystem blkid names in a line such as
/// `/dev/block/dm-8: LABEL="data" UUID="…" TYPE="f2fs"`.
fn named(said: &str) -> Option<String> {
    said.split_whitespace().find_map(|field| {
        let value = field.strip_prefix("TYPE=")?.trim_matches('"');
        (!value.is_empty()).then(|| value.to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_filesystem_is_read_off_the_line_blkid_prints() {
        assert_eq!(named("/dev/block/dm-8: TYPE=\"f2fs\"\n").as_deref(), Some("f2fs"));
        assert_eq!(named("/dev/block/dm-9: LABEL=\"metadata\" UUID=\"2d0f\" TYPE=\"ext4\"").as_deref(), Some("ext4"));
    }

    #[test]
    fn a_partition_blkid_makes_nothing_of_holds_no_filesystem_it_knows() {
        assert_eq!(named(""), None, "a partition it says nothing about");
        assert_eq!(named("/dev/block/dm-8: PTTYPE=\"dos\""), None, "a partition table is not a filesystem");
    }
}
