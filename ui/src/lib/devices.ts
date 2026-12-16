// How drives are shown: icon, one-line description, how full.

import type { Volume, VolumeKind } from "./api";
import type { IconName } from "./icons";
import { bytes } from "./format";

/** Drives of 500 GB or more are probably hard disks, not sticks. */
const HDD_BYTES = 500e9;

export function volumeIcon(kind: VolumeKind | null, total = 0): IconName {
  if (kind === "home") return "laptop";
  if (kind === "internal" || total >= HDD_BYTES) return "hdd";
  if (kind === "removable" || kind === "external") return "usb";
  return "folder";
}

/** Plugged in over USB or a card reader (for time estimates), as far as QFO knows. */
export function isPlugged(kind: VolumeKind | null): boolean {
  return kind === "removable" || kind === "external";
}

/** What the drive is, in words: never "removable" without the system saying so. */
export function kindLabel(kind: VolumeKind): string {
  switch (kind) {
    case "home":
      return "This computer";
    case "internal":
      return "Internal drive";
    case "removable":
      return "Removable drive";
    case "external":
      return "External drive";
  }
}

/** "Local disk · 412 GB free", "32 GB exFAT · 11.4 GB free". */
export function volumeMeta(v: Volume): string {
  const free = `${bytes(v.free_bytes)} free`;
  if (v.kind === "home") return `Local disk · ${free}`;
  return `${bytes(v.total_bytes)} ${fsLabel(v.fs)} · ${free}`.replace(/\s+·/, " ·");
}

/** Friendly file system names. */
export function fsLabel(fs: string): string {
  const n = fs.toLowerCase().replace(/^fuse\./, "");
  const known: Record<string, string> = {
    vfat: "FAT32",
    msdos: "FAT32",
    fat32: "FAT32",
    exfat: "exFAT",
    ntfs: "NTFS",
    ntfs3: "NTFS",
    "ntfs-3g": "NTFS",
    fuseblk: "",
    ext4: "ext4",
    apfs: "APFS",
    hfs: "Mac OS Extended",
    btrfs: "Btrfs",
    xfs: "XFS",
  };
  return n in known ? known[n] : fs;
}

/** Used space, 0..100. */
export function usedPercent(v: Volume): number {
  if (!v.total_bytes) return 0;
  return Math.max(0, Math.min(100, ((v.total_bytes - v.free_bytes) / v.total_bytes) * 100));
}

export function roleLabel(role: Volume["role"]): string {
  return role === "destination" ? "Destination" : role === "source" ? "Source" : "Ready";
}
