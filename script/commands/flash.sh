#!/usr/bin/env bash
# commands/flash.sh — 原 flash.sh 的全部逻辑与安全检查，改为 CLI 传参。
# 用法: ./manage.sh flash DEVICE [--image PATH] [--keep|--erase] [--yes] [--dry-run]
#
# 安全检查（一项不可少）:
#   root 权限、整盘设备（TYPE=disk）、挂载检查（交互模式可询问正常卸载）、
#   镜像存在且 >= 321 MiB、工具齐全、检测 CAOSDATA 后选择保留/擦除、
#   输入设备路径二次确认、写入前复查挂载。
# 非交互（非 TTY）模式必须显式指定 --keep 或 --erase 和 --yes。

source "$MANAGE_DIR/script/lib/flash.sh"

cmd_flash_usage() {
    cat <<'EOF'
用法: ./manage.sh flash DEVICE [--image PATH] [--keep|--erase] [--yes] [--dry-run]

参数:
  DEVICE       目标整盘设备（如 /dev/sdX；不能是分区）
  --image P    镜像路径（默认 <output>/images/sdcard.img）
  --keep       保留 CAOSDATA，只更新 CAOSBOOT/CAOSROOT（不改 GPT）
  --erase      重写整盘并清空 CAOSDATA
  --yes        跳过交互确认（非交互模式必填；不代表授权卸载）
  --dry-run    只打印将执行的 dd 命令，不写入

说明:
  目标盘或其分区仍挂载时，交互模式会列出挂载点并询问是否正常卸载；
  非交互模式与 --yes 不会自动卸载，需先手动卸载。--dry-run 不卸载、
  不询问，发现挂载会拒绝执行。

示例:
  sudo ./manage.sh flash /dev/sdX
  sudo ./manage.sh flash /dev/sdX --image out.img --erase --yes
  ./manage.sh flash /dev/sdX --dry-run
EOF
}

cmd_flash() {
    local device_arg="" image_arg="" keep=0 erase=0 assume_yes=0
    while [ "$#" -gt 0 ]; do
        case "$1" in
            -h|--help) cmd_flash_usage; return 0 ;;
            --image)   [ "$#" -ge 2 ] || die 2 "flash: --image 需要路径参数"; image_arg=$2; shift ;;
            --image=*) image_arg=${1#*=} ;;
            --keep)    keep=1 ;;
            --erase)   erase=1 ;;
            --yes)     assume_yes=1 ;;
            --dry-run) FLASH_DRY_RUN=1 ;;
            *)         device_arg=$1 ;;
        esac
        shift
    done

    [ -n "$device_arg" ] || die 2 "用法: ./manage.sh flash DEVICE [--image PATH] [--keep|--erase] [--yes] [--dry-run]"
    if [ "$keep" -eq 1 ] && [ "$erase" -eq 1 ]; then
        die 2 "flash: --keep 与 --erase 互斥"
    fi

    # 烧录写的是块设备而非 output/，但按锁约定 flash 仍取排他锁
    acquire_lock exclusive

    # ---- 工具与身份 ----
    local tool
    for tool in lsblk blockdev dd stat readlink grep sync; do
        need "$tool" "烧录必需"
    done
    [ "$(id -u)" -eq 0 ] || die 1 "烧录需要 root 权限，例如: sudo ./manage.sh flash $device_arg --keep"

    # ---- 设备安全断言 ----
    local device
    device="$(resolve_device "$device_arg")"
    assert_disk_device "$device"

    # ---- 镜像 ----
    if [ -n "$image_arg" ]; then
        IMAGE_PATH="$(abspath "$image_arg")"
    else
        IMAGE_PATH="$SDCARD_IMAGE"
    fi
    [ -f "$IMAGE_PATH" ] || die 1 "镜像不存在: $IMAGE_PATH（可先运行 ./manage.sh build，或用 --image 指定）"
    local image_bytes min_bytes
    image_bytes="$(stat -c '%s' -- "$IMAGE_PATH")"
    min_bytes=$((321 * 1024 * 1024))
    [ "$image_bytes" -ge "$min_bytes" ] || die 1 "镜像小于预期分区布局（>= 321 MiB），拒绝烧录: $IMAGE_PATH"

    # ---- 分区处理策略 ----
    local boot_part root_part data_part public_part action
    boot_part="$(find_partition_by_label "$device" CAOSBOOT)"
    root_part="$(find_partition_by_label "$device" CAOSROOT)"
    data_part="$(find_partition_by_label "$device" CAOSDATA)"
    public_part="$(find_partition_by_label "$device" CAOSPUBLIC)"

    if [ -n "$data_part" ]; then
        log "[CAOS][flash] 检测到证书数据分区: $data_part"
        if [ "$keep" -eq 1 ]; then
            action=keep
        elif [ "$erase" -eq 1 ]; then
            action=erase
        elif [ "$FLASH_DRY_RUN" -eq 1 ]; then
            die 2 "dry-run 检测到 CAOSDATA，请指定 --keep 或 --erase 以确定写入范围"
        elif [ -t 0 ]; then
            log "[CAOS][flash] 选择：保留 CAOSDATA（只更新系统），或擦除（重写整盘并清空 CAOSDATA）。"
            local choice
            while true; do
                read -r -p '请输入 [保留(k)/擦除(e)/取消(q)]：' choice || die 1 "读取输入失败"
                case "$choice" in
                    保留|keep|K|k) action=keep; break ;;
                    擦除|erase|E|e) action=erase; break ;;
                    取消|cancel|Q|q) die 0 "已取消" ;;
                    *) log "[CAOS][flash] 请输入: 保留(k) / 擦除(e) / 取消(q)。" ;;
                esac
            done
        else
            die 2 "非交互模式必须指定 --keep 或 --erase 和 --yes"
        fi
    else
        log "[CAOS][flash] 未检测到 CAOSDATA 分区，将写入完整镜像。"
        action=erase
    fi

    if [ "$action" = "keep" ]; then
        if [ -z "$public_part" ]; then
            log "[CAOS][flash] 注意: 目标盘没有 CAOSPUBLIC 分区（旧 3 分区布局）。"
            log "[CAOS][flash] --keep 不修改 GPT，本次只更新 CAOSBOOT/CAOSROOT；CAOSPUBLIC 不会出现。"
            log "[CAOS][flash] 需要该分区时，请先备份 CAOSDATA，再用 --erase 全盘重写并恢复（见 docs/operations.md）。"
        else
            log "[CAOS][flash] 保留 CAOSPUBLIC 分区（$public_part），不写入该分区。"
        fi
    fi

    # ---- 挂载状态与交互式卸载 ----
    # 放在镜像/模式预检之后：镜像无效或用户取消策略选择时不会改动挂载状态。
    local mount_listing
    mount_listing="$(flash_list_mounts "$device")" || die 1 "无法读取目标设备的挂载状态: $device"
    if [ -n "$mount_listing" ]; then
        local node mp i
        local -a mount_nodes=() mountpoints=()
        while IFS=$'\t' read -r node mp; do
            [ -n "$mp" ] || continue
            mount_nodes+=("$node")
            mountpoints+=("$mp")
        done <<< "$mount_listing"

        log "[CAOS][flash] 目标设备或其分区仍处于挂载状态: $device"
        for i in "${!mountpoints[@]}"; do
            log "  ${mount_nodes[$i]} -> ${mountpoints[$i]}"
        done

        if [ "$FLASH_DRY_RUN" -eq 1 ]; then
            die 1 "dry-run 不会卸载或写入：请先手动卸载上述挂载点后重试: $device"
        fi
        if [ "$assume_yes" -eq 1 ] || [ ! -t 0 ]; then
            die 1 "非交互模式或 --yes 不会自动卸载：请先手动卸载上述挂载点后重试: $device"
        fi

        # 交换分区等非路径挂载项无法用 umount 解除，不能当作普通挂载点尝试卸载。
        for mp in "${mountpoints[@]}"; do
            case "$mp" in
                /*) ;;
                *) die 1 "目标设备存在无法通过 umount 解除的挂载项: $mp。请先手动处理后重试: $device" ;;
            esac
        done

        if ! confirm "是否尝试正常卸载这些挂载点并继续？"; then
            die 0 "已取消：未卸载任何挂载点，也未写入。"
        fi

        # 只有在确实需要卸载且用户同意后才要求 umount。
        need umount "卸载目标设备挂载点"
        if ! flash_unmount_mountpoints "${mountpoints[@]}"; then
            die 1 "卸载失败，已停止且不会写入 $device。请检查占用进程（如 fuser/lsof）或手动卸载后重试。"
        fi

        local remaining
        remaining="$(flash_list_mounts "$device")" || die 1 "卸载后无法重新检查挂载状态: $device"
        if [ -n "$remaining" ]; then
            log "[CAOS][flash] 卸载后仍检测到挂载点："
            while IFS=$'\t' read -r node mp; do
                [ -n "$mp" ] || continue
                log "  $node -> $mp"
            done <<< "$remaining"
            die 1 "卸载后仍检测到挂载点，已停止且不会写入 $device。请检查占用进程（如 fuser/lsof）或手动卸载后重试。"
        fi
    fi

    # ---- 二次确认 ----
    log "[CAOS][flash] 目标设备: $device"
    log "[CAOS][flash] 镜像文件: $IMAGE_PATH ($image_bytes bytes)"
    log "[CAOS][flash] 模式:     $action"
    if [ "$FLASH_DRY_RUN" -eq 1 ]; then
        log "[CAOS][flash] [dry-run] 以下为将执行的写入命令:"
        if [ "$action" = "keep" ]; then
            flash_keep "$IMAGE_PATH" "$boot_part" "$root_part"
        else
            flash_erase "$IMAGE_PATH" "$device"
        fi
        log "[CAOS][flash] [dry-run] 未写入任何数据。"
        return 0
    fi
    if [ "$assume_yes" -ne 1 ]; then
        local confirmation
        if [ ! -t 0 ]; then
            die 2 "非交互模式必须指定 --keep 或 --erase 和 --yes"
        fi
        read -r -p "输入设备路径 $device 以确认：" confirmation || die 1 "读取确认输入失败"
        [ "$confirmation" = "$device" ] || die 1 "设备确认不匹配，已取消。"
    fi

    # 缩短卸载检查与 dd 之间的窗口：确认后、写入前再复查一次。
    assert_not_mounted "$device"

    # ---- 写入 ----
    if [ "$action" = "keep" ]; then
        if [ -z "$boot_part" ] || [ -z "$root_part" ]; then
            die 1 "保留模式要求目标盘同时存在 CAOSBOOT 和 CAOSROOT 分区。"
        fi
        assert_min_size "$boot_part" $((64 * 1024 * 1024)) "CAOSBOOT 分区"
        assert_min_size "$root_part" $((64 * 1024 * 1024)) "CAOSROOT 分区"
        flash_keep "$IMAGE_PATH" "$boot_part" "$root_part"
    else
        assert_min_size "$device" "$image_bytes" "目标盘"
        flash_erase "$IMAGE_PATH" "$device"
    fi

    sync
    log "[CAOS][flash] 烧录完成。安全弹出介质后再拔出。"
}
