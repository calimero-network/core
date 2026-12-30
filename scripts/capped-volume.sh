#!/usr/bin/env bash
# Mount a volume like a Cloud node's data disk: LUKS2 with integrity and ext4, on a device whose write
# speed is capped. Linux, as root: capped-volume.sh <directory> <MiB a second> <writes a second>
set -euo pipefail
dir=$1 mib=$2 iops=$3

apt-get update -qq
apt-get install -y -qq cryptsetup-bin qemu-utils
for module in nbd dm_crypt dm_integrity; do modprobe "$module"; done

work=$(mktemp -d)
key=$work/key
head -c 64 /dev/urandom >"$key"
# A runner's second disk, where it has one.
if [ "$(df --output=avail -BG /mnt | tail -1 | tr -dc 0-9)" -ge 20 ]; then work=$(mktemp -d -p /mnt); fi
image=$work/disk.img
fallocate -l 16G "$image"

attach() {
  qemu-nbd --fork --connect=/dev/nbd0 "$@"
  timeout 30 sh -c 'until [ "$(blockdev --getsize64 /dev/nbd0)" -gt 0 ]; do sleep 0.1; done'
}

# Formatted at full speed: the integrity tags of the whole device are written first.
attach --cache=none --aio=native --format=raw "$image"
cryptsetup luksFormat --type luks2 --cipher aes-xts-plain64 --key-size 512 --sector-size 4096 \
  --integrity hmac-sha256 --pbkdf pbkdf2 --pbkdf-force-iterations 1000 --batch-mode --key-file "$key" /dev/nbd0
qemu-nbd --disconnect /dev/nbd0
timeout 30 sh -c 'while [ -e /sys/block/nbd0/pid ]; do sleep 0.1; done'

file=driver=raw,file.driver=file,file.filename=$image,file.cache.direct=on,file.aio=native
attach --object "throttle-group,id=cap,x-bps-write=$((mib * 1048576)),x-iops-write=$iops" \
  --image-opts "driver=throttle,throttle-group=cap,file.${file//,/,file.}"
cryptsetup open --type luks2 --key-file "$key" /dev/nbd0 capped
# The journal a 100 GB volume gets.
mkfs.ext4 -q -J size=512 /dev/mapper/capped
mkdir -p "$dir"
mount /dev/mapper/capped "$dir"
chmod 777 "$dir"
