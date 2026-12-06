#!/usr/bin/env bash
# flash.sh — 可复用的烧录原语：设备识别/安全断言/挂载点枚举与卸载/按标签找分区/写入。
# 交互流程（保留/擦除选择、卸载确认、二次确认）在 commands/flash.sh；本文件只放机制。

# FLASH_DRY_RUN=1 时所有写入只打印命令，不执行
FLASH_DRY_RUN="${FLASH_DRY_RUN:-0}"

_dd_run() {
    if [ "$FLASH_DRY_RUN" -eq 1 ]; then
        log "[CAOS][flash] [dry-run] dd $*"
        return 0
    fi
    dd "$@"
}

# resolve_device DEV —— 规范化为真实路径并断言是块设备
resolve_device() {
    local dev
    dev="$(readlink -f -- "$1")" || die 1 "无法解析设备路径: $1"
    [ -b "$dev" ] || die 1 "不是块设备: $dev"
    printf '%s' "$dev"
}

# assert_disk_device DEV —— 必须是整盘（TYPE=disk），不能是分区
assert_disk_device() {
    local dev=$1 dtype
    dtype="$(lsblk -dnro TYPE -- "$dev")"
    [ "$dtype" = "disk" ] || die 1 "必须是整盘设备（TYPE=disk），不能是分区: $dev"
}

# flash_list_mounts DEV —— 输出目标盘及其后代的挂载点，每行 "<设备>\t<挂载点>"。
# 用 lsblk --pairs 的 key="value" 稳定格式：值里的空格等字符被转义/保留在引号内，
# 不会因挂载点含空格而被拆错；同一设备多个挂载点在 MOUNTPOINTS 中以 \x0a 分隔。
flash_list_mounts() {
    local dev=$1 listing line name mps mp
    listing="$(lsblk -nPp -o NAME,MOUNTPOINTS -- "$dev")" || return 1
    while IFS= read -r line; do
        [ -n "$line" ] || continue
        [[ $line =~ ^NAME=\"([^\"]*)\"[[:space:]]+MOUNTPOINTS=\"([^\"]*)\"$ ]] || continue
        name=${BASH_REMATCH[1]}
        mps=${BASH_REMATCH[2]}
        [ -n "$mps" ] || continue
        while IFS= read -r mp; do
            [ -n "$mp" ] || continue
            printf '%s\t%s\n' "$name" "$mp"
        done < <(printf '%b\n' "$mps")
    done <<< "$listing"
}

# assert_not_mounted DEV —— 整盘及其任一分区均不得处于挂载状态
assert_not_mounted() {
    local dev=$1 mounts
    mounts="$(flash_list_mounts "$dev")" || die 1 "无法读取目标设备的挂载状态: $dev"
    [ -z "$mounts" ] || die 1 "目标盘或其分区仍已挂载，请先卸载: $dev"
}

# flash_unmount_mountpoints MOUNTPOINT... —— 正常卸载给定挂载点，子挂载先于父挂载。
# 调用方必须先确认这些挂载点属于目标设备并已获得用户同意；任一卸载失败即返回非零。
# 仅使用普通 umount（不接受 -f/-l），路径按字节逆序保证嵌套挂载的安全顺序。
flash_unmount_mountpoints() {
    [ "$#" -gt 0 ] || return 0
    local mp
    local -a ordered=()
    mapfile -t ordered < <(printf '%s\n' "$@" | LC_ALL=C sort -ru)
    for mp in "${ordered[@]}"; do
        [ -n "$mp" ] || continue
        case "$mp" in
            /*) ;;
            *)
                log "[CAOS][flash] 无法通过 umount 卸载非路径挂载项: $mp"
                return 1
                ;;
        esac
        log "[CAOS][flash] 正常卸载: $mp"
        umount -- "$mp" || return 1
    done
    return 0
}

# find_partition_by_label DEV LABEL —— 按分区标签返回设备路径，找不到输出空
find_partition_by_label() {
    local dev=$1 label=$2
    lsblk -nrpo NAME,PARTLABEL -- "$dev" \
        | awk -v label="$label" '$2 == label { print $1; exit }'
}

# assert_min_size NODE BYTES DESC
assert_min_size() {
    local node=$1 min_bytes=$2 desc=$3 actual_bytes
    need blockdev
    actual_bytes="$(blockdev --getsize64 "$node")" \
        || die 1 "无法读取$desc容量: $node"
    case "$actual_bytes" in
        ''|*[!0-9]*) die 1 "读取到无效的$desc容量（$actual_bytes）: $node" ;;
    esac
    [ "$actual_bytes" -ge "$min_bytes" ] \
        || die 1 "$desc 小于预期大小（$(numfmt --to=iec -- "$min_bytes" 2>/dev/null || printf '%s 字节' "$min_bytes")）: $node"
}

# flash_keep IMAGE BOOT_PART ROOT_PART —— 保留模式：只重写 ESP 与 rootfs。
# 偏移与原 flash.sh 保持一致：ESP 从镜像 1 MiB 处起 64 MiB，rootfs 从 65 MiB 处起 64 MiB
# （与 genimage.cfg 的 GPT 布局耦合）。
# 此模式刻意不写 GPT、CAOSDATA 或 CAOSPUBLIC：旧介质保持原分区表，
# 不会因为新镜像增加了 p4 而被静默改写或丢失数据。
flash_keep() {
    local image=$1 boot_part=$2 root_part=$3
    log "[CAOS][flash] 更新 CAOSBOOT..."
    _dd_run "if=$image" "of=$boot_part" bs=1M skip=1 count=64 conv=fsync status=progress
    log "[CAOS][flash] 更新 CAOSROOT..."
    _dd_run "if=$image" "of=$root_part" bs=1M skip=65 count=64 conv=fsync status=progress
}

# flash_erase IMAGE DEVICE —— 擦除模式：整盘重写
flash_erase() {
    local image=$1 device=$2
    _dd_run "if=$image" "of=$device" bs=4M conv=fsync status=progress
}
