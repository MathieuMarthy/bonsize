pub mod cache;
pub mod file_model;
pub mod file_size;

use crate::scanner::file_model::FileModel;
use crate::scanner::file_size::{
    ScanOptions, SizeType, get_file_size_logical, get_file_size_physical,
};
use rayon::iter::{IntoParallelIterator, ParallelIterator};
use std::collections::HashSet;
use std::fs::{self, Metadata};
use std::path::PathBuf;

/// Kernel virtual filesystems have fake sizes (e.g. /proc/kcore is 128TB);
/// fuse.portal re-exposes files stored elsewhere and makes the scan hang.
const PSEUDO_FS: [&str; 5] = ["proc", "sysfs", "devtmpfs", "devpts", "fuse.portal"];

/// Mount points of `PSEUDO_FS`, parsed from a `/proc/self/mounts`-formatted string.
fn pseudo_fs_mounts(mounts: &str) -> HashSet<PathBuf> {
    mounts
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace().skip(1);
            let target = fields.next()?;
            let fs_type = fields.next()?;
            PSEUDO_FS.contains(&fs_type).then(|| PathBuf::from(target))
        })
        .collect()
}

pub fn get_directory_size(path: &PathBuf, options: &ScanOptions) -> FileModel {
    let mut root_file = FileModel::new(path.to_path_buf(), true, 0);

    let get_file_size = match options.size_type {
        SizeType::Logical => get_file_size_logical,
        SizeType::Physical => get_file_size_physical,
    };

    if let Ok(metadata) = fs::metadata(path) {
        root_file.size = get_file_size(&metadata);
    }

    // empty on non-Linux systems: nothing is skipped there
    let skipped = pseudo_fs_mounts(&fs::read_to_string("/proc/self/mounts").unwrap_or_default());

    scan_directory(&mut root_file, options, get_file_size, &skipped);
    root_file
}

fn scan_directory(
    parent_dir: &mut FileModel,
    options: &ScanOptions,
    get_file_size: fn(&Metadata) -> u64,
    skipped: &HashSet<PathBuf>,
) {
    let entries: Vec<_> = match fs::read_dir(&parent_dir.path) {
        Ok(paths) => paths
            .filter_map(|entry| match entry {
                Ok(e) => Some(e),
                Err(_) => {
                    if !options.quiet {
                        eprintln!(
                            "Error: Unable to read a file in directory '{:?}'",
                            parent_dir.path
                        );
                    }
                    None
                }
            })
            .collect(),
        Err(_) => {
            if !options.quiet {
                eprintln!("Error: Unable to read directory '{:?}'", parent_dir.path);
            }
            return;
        }
    };

    let children: Vec<FileModel> = entries
        .into_par_iter()
        .filter_map(|file| {
            let file_type = match file.file_type() {
                Ok(ft) => ft,
                Err(_) => {
                    if !options.quiet {
                        eprintln!(
                            "Error: Unable to determine the type of a file in directory '{:?}'",
                            file.path()
                        );
                    }
                    return None;
                }
            };

            if file_type.is_symlink() {
                return None;
            }

            let path = file.path();
            if file_type.is_dir() && skipped.contains(&path) {
                return None;
            }

            let depth = parent_dir.depth + 1;
            let mut file_model = FileModel::new(path, file_type.is_dir(), depth);

            file_model.size = file
                .metadata()
                .inspect_err(|_| {
                    if !options.quiet {
                        eprintln!(
                            "Error: Unable to determine the size of '{:?}'",
                            file_model.path
                        );
                    }
                })
                .map(|m| get_file_size(&m))
                .unwrap_or(0);

            if file_type.is_dir() {
                scan_directory(&mut file_model, options, get_file_size, skipped);
            }

            Some(file_model)
        })
        .collect();

    parent_dir.size += children.iter().map(|c| c.size).sum::<u64>();
    parent_dir.children = children;

    parent_dir.children.sort_unstable_by(|a, b| {
        b.is_directory
            .cmp(&a.is_directory)
            .then_with(|| b.size.cmp(&a.size))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pseudo_fs_mounts_keeps_only_virtual_filesystems() {
        let mounts = "proc /proc proc rw 0 0\n\
                      sysfs /sys sysfs rw 0 0\n\
                      /dev/nvme0n1p2 / btrfs rw 0 0\n\
                      tmpfs /tmp tmpfs rw 0 0\n\
                      portal /run/user/1000/doc fuse.portal rw 0 0\n\
                      malformed\n";
        let skipped = pseudo_fs_mounts(mounts);
        assert_eq!(skipped, HashSet::from([
                PathBuf::from("/proc"),
                PathBuf::from("/sys"),
                PathBuf::from("/run/user/1000/doc"),
            ]));
    }
}
