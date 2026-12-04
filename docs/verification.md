# 验收与复验

`./manage.sh verify` 是官方验收入口（构建 Stage 4，只读，可反复执行）。本章给出等价的手工复验方法与检查点。构建产物每次不同（大小、哈希随构建变化），以 `./manage.sh package` 生成的 `SHA256SUMS` 为准，本文不记录具体数值。

## Rust 侧

```bash
cd caos-ca
cargo build --release --locked --target x86_64-unknown-linux-musl
cargo clippy --release --locked -- -D warnings
cargo fmt -- --check
cargo test --release --target x86_64-unknown-linux-musl
```

检查点：

- `file target/x86_64-unknown-linux-musl/release/caos-ca` 输出含 `statically linked`（或 `static-pie linked`）；
- 单元测试全部通过（覆盖审计链篡改检测、根密钥封装 round-trip、mlock 缓冲区、序列号规范化、配置校验、CSR 签发与扩展策略、`export` 的 CLI 解析/证书与私钥导出/不覆盖/CSR 来源不导出私钥）。

## 内核配置

最终配置在 `output/build/linux-6.18.55/.config`：

```bash
grep -nE '^(# CONFIG_(NET|INET|IPV6|PACKET|MODULES|MSDOS_PARTITION|SWAP|ZRAM) is not set|CONFIG_(PARTITION_ADVANCED|STRICT_KERNEL_RWX|RANDOMIZE_BASE|EFI_PARTITION|DM_CRYPT|SQUASHFS_XZ|CRYPTO_AES|CRYPTO_XTS)=y)' \
    output/build/linux-6.18.55/.config
grep -cE '^CONFIG_(NET|INET|IPV6|PACKET)=' output/build/linux-6.18.55/.config   # 期望 0
```

禁用 swap 的专项复验（`manage.sh verify` 自动执行同样的精确行检查）：

```bash
grep -n '^# CONFIG_SWAP is not set$' output/build/linux-6.18.55/.config   # 期望恰好一行
grep -cE '^CONFIG_SWAP=' output/build/linux-6.18.55/.config               # 期望 0
```

预期结果：第一条命令输出一行 `NNN:# CONFIG_SWAP is not set`（行号随文件变化）；第二条输出 `0`。第一条无输出（禁用行缺失）、第二条非 0（被写成 `CONFIG_SWAP=y`）或禁用行格式不符，都说明禁用未生效；`manage.sh verify` 对这三种情况均判失败。

检查点与已知的 Kconfig 行为：

- `CONFIG_NET=n`、`CONFIG_MODULES=n`、`CONFIG_STRICT_KERNEL_RWX=y`、`CONFIG_RANDOMIZE_BASE=y`；
- `CONFIG_SWAP=n`、`CONFIG_ZRAM=n`：内核不包含交换支持，`swapon`/`swapoff` 系统调用不存在，任何用户态工具都无法启用交换设备、交换文件或 zram swap；`ZSWAP`/`FRONTSWAP`/`THP_SWAP`/`HIBERNATION`（挂起到磁盘）都依赖 SWAP，禁用后被 Kconfig 隐藏，最终 `.config` 中不再出现这些行；
- `CONFIG_EFI_PARTITION=y`（`root=PARTLABEL=CAOSROOT` 依赖 GPT 分区名解析），`# CONFIG_MSDOS_PARTITION is not set`；
- `CONFIG_DM_CRYPT=y`、`CONFIG_CRYPTO_AES=y`、`CONFIG_CRYPTO_XTS=y`（挂载后 dm-crypt 数据路径），cryptsetup 使用 gcrypt 用户态后端（AF_ALG 在 `CONFIG_NET=n` 下不可用）；
- `CONFIG_NET=n` 后 `INET`/`IPV6`/`PACKET` 依赖项被 Kconfig 隐藏，最终 `.config` 中没有它们的行——`linux.fragment` 中的强制声明已生效为"网络栈整体不存在"；
- `CONFIG_MODULES=n` 时 `STRICT_MODULE_RWX` 符号本身被隐藏，最终 `.config` 仅保留 `CONFIG_ARCH_HAS_STRICT_MODULE_RWX=y`；
- 显示控制台：`CONFIG_DRM_FBDEV_EMULATION`/`CONFIG_DRM_SIMPLEDRM`/`CONFIG_SYSFB_SIMPLEFB`/`CONFIG_FRAMEBUFFER_CONSOLE`/`CONFIG_FRAMEBUFFER_CONSOLE_DETECT_PRIMARY` 为 `y`，`CONFIG_FB` 为 `n`（由 DRM fbdev 提供 `fb0`/fbcon）。

musl 补丁守卫（`manage.sh verify` 自动检查）：`output/build/musl-*/src/passwd/nscd_query.c` 含 `|| errno == ENOSYS`。

运行期辅助检查（在目标机或 QEMU 会话中手动执行；`manage.sh verify` 只读离线镜像，不覆盖运行时状态）：

```bash
cat /proc/swaps   # 应只有表头，无任何活动条目
```

## GPT / ESP / CAOSPUBLIC / rootfs

```bash
python3 caos-buildroot/board/caos/validate-image.py \
    output/images/sdcard.img output/images/boot.vfat output/images/public.vfat
sfdisk --verify output/images/sdcard.img
sgdisk -v output/images/sdcard.img
file -s output/images/boot.vfat
file -s output/images/public.vfat
grub-script-check caos-buildroot/board/caos/grub-builtin.cfg
grub-script-check caos-buildroot/board/caos/grub.cfg
```

检查点：

- `table: GPT (standard protective MBR, no BIOS boot code)`：保护性 MBR 前 440 字节全 `00`、唯一表项 `status=0x00, type=0xee`、无 `0x80` active 标志；
- 恰好 4 个分区，顺序为 p1 `CAOSBOOT`（ESP 类型 `c12a7328-...`）、p2 `CAOSROOT`、p3 `CAOSDATA`、p4 `CAOSPUBLIC`；后三者为 Linux filesystem（`0fc63daf-...`），p4 **不是** ESP；
- p4 大小恰好 64 MiB，`CAOSPUBLIC: FAT32 label CAOSPUBLIC, 64 MiB, empty, Linux data partition`；FAT 卷标与 GPT 名称均为 `CAOSPUBLIC`，根目录除卷标外没有文件或目录；
- `ESP: FAT32 label CAOSBOOT`，内含 `\EFI\BOOT\BOOTX64.EFI`、`\EFI\BOOT\grub.cfg`、`\zImage`；OEM-ID 为 `mkfs.fat`（不是 SYSLINUX）；不存在 `extlinux`/`ldlinux.sys`/`ldlinux.c32`；
- GRUB EFI 应用为 `PE32+ executable for EFI (application), x86-64`，`objdump -p` 的 `Subsystem` 为 `EFI application`；内嵌脚本含 `search --no-floppy --label CAOSBOOT` 与 `configfile ($root)/EFI/BOOT/grub.cfg`；
- `grub.cfg` 菜单项的 `linux` 行含 `root=PARTLABEL=CAOSROOT rootfstype=squashfs ro rootwait`（当前为 Local/Serial 两个 console 入口，见 [design.md](design.md#镜像布局与启动链)）；
- `CAOSDATA: all zero, no LUKS header`（p3 全零，保留首次启动手工 `luksFormat` 的契约）。

squashfs 内容：

```bash
unsquashfs -lln output/images/rootfs.squashfs | grep -E 'caos-ca|config.toml|mnt/ca-data|shadow'
```

检查点：`/usr/bin/caos-ca` 为 `root:root 0755`；`/etc/caos-ca/config.toml` 为 `root:root 0444`；`/mnt/ca-data` 属主 `caos:caos`（1000:1000）；`/etc/shadow` 为 `root:root 0600`；存在 `S10caos-data`、`S20caos-ca`、`cryptsetup`、`dmsetup`、`mkfs.ext4`、`blkid`；从 squashfs 提取的 `caos-ca` SHA-256 与 `caos-buildroot/board/caos/rootfs-overlay/usr/bin/caos-ca` 一致。镜像中不存在 `ssh`/`sshd`、`curl`、`wget`、`ip`、`ifconfig`、`route`、`ping`、`telnet`、`tftp`、`udhcpc`、`wpa_supplicant`、`nc`、`nslookup` 等网络命令，也不存在 `/etc/network` 与 `/etc/init.d/S40network`。

swap 相关用户态工具：BusyBox 不含 `mkswap`/`swapon`/`swapoff` applet（`busybox.fragment` 关闭）。util-linux basic set（`BR2_PACKAGE_UTIL_LINUX_BINARIES`）仍安装 `swapon`/`swapoff`/`mkswap`/`swaplabel`——Buildroot 的 util-linux Config.in 没有这几个工具的单独开关，去掉 basic set 会连带失去 `blkid`/`findfs`（`S10caos-data` 依赖它们解析 GPT 分区标签），因此保留。`CONFIG_SWAP=n` 下这些二进制调用 `swapon(2)`/`swapoff(2)` 会得到 `ENOSYS`（系统调用未编入内核），无法启用任何交换空间。`zramctl` 未选入（`BR2_PACKAGE_UTIL_LINUX_ZRAMCTL` 未设置）。

## QEMU UEFI 启动验证

用宿主机 QEMU + OVMF 对 `sdcard.img` 做纯 UEFI 启动（建议在 qcow2 覆盖层上进行，不写回原始镜像）：

1. 将镜像作为 `qemu-xhci` 下的 `usb-storage` 设备，串口输出到文件；
2. 确认启动链：UEFI 固件 → GRUB 菜单 → 内核 → `PARTLABEL=CAOSROOT` 挂载 squashfs → `caos login:`；
3. 仅保留图形 framebuffer 时，确认本地屏幕显示内核日志与登录提示；可用 QEMU monitor `sendkey` 从本地 console 输入 `root`，验证 `tty1` 键盘输入链路；`screendump` 留存截图；
4. LUKS2 流程：`cryptsetup luksFormat --type luks2 --label CAOSDATA` → `luksOpen` → `cryptsetup status`（期望 `type: LUKS2`、`cipher: aes-xts-plain64`）→ `mkfs.ext4 -L CAOS-DATA` → 挂载/读写/卸载 → `cryptsetup close`；全程不应出现 `Cannot initialize crypto backend` 或 `Failed to set pbkdf parameters`。

注意：QEMU 验证覆盖 UEFI→GRUB→内核→init→login 与 LUKS2，但不能替代目标机的 USB 控制器、GPU/固件和 Secure Boot 兼容性测试。

## caos-ca 功能自测

用临时配置文件和临时数据目录（开发机上即可，或从最终 squashfs 提取二进制执行）：

1. `caos-ca init`：成功生成根/中间 CA、加密根私钥、初始审计记录；
2. `caos-ca verify`：通过；
3. `caos-ca issue --cn <cn> --san <dns> --san <ip>`：签发带 DNS+IP SAN 的终端证书；`openssl verify -CAfile root-ca.crt -untrusted intermediate-ca.crt leaf.crt` 返回 `OK`；
4. `caos-ca list`：依次正确显示 `active` / `expired` / `revoked`；
5. `caos-ca revoke --serial <serial>`：更新吊销列表并追加审计；**重复吊销必须以 `already revoked` 失败**；
6. `caos-ca verify` 再次通过，计数与吊销一致；
7. `caos-ca sign --csr <csr.pem> --out <cert.pem>`：签发终端证书，输出含 `serial`/`common name`/`certificate`/`stored copy`；证书由中间 CA 签名且包含 CSR 的公钥，`db/issued/<serial>.key` 不存在，`metadata.json` 中该记录 `key_source` 为 `csr`；审计链多一条 `sign-csr`；请求成为 CA 的 CSR 必须被拒绝；
8. `caos-ca export <serial> <path> --key <key-path>`：同时导出证书与私钥，输出含 `key source: ca`、`certificate`、`private key`；导出文件与 `db/issued/<serial>.crt`、`db/issued/<serial>.key` 一致，私钥文件权限 `0600`、证书 `0644`，审计链多一条 `export-key`；
9. 导出回归：未知序列号失败且不创建文件；证书或私钥目标已存在时失败且原文件内容不变；`key_source` 为 `csr` 的证书带 `--key` 必须失败；已吊销证书可导出但 `status` 为 `revoked` 并打印警告；
10. 中间 CA 私钥与证书公钥哈希一致；`root-ca.key.enc` 中不含明文 `PRIVATE KEY` 字符串。

### 独立复核审计链

把 `audit.jsonl` 复制到工作站后，可用等价的 Python 代码重算链（注意 `json.dumps` 必须使用紧凑分隔符和 UTF-8，不转义非 ASCII）：

```python
import hashlib, json, sys

path = sys.argv[1]
prev = "0" * 64
with open(path, "r", encoding="utf-8") as f:
    for n, line in enumerate(f, 1):
        rec = json.loads(line)
        assert rec["prev_hash"] == prev, f"line {n}: prev_hash"
        assert rec["time_source"] == "system_clock", f"line {n}: time_source"
        payload = {
            "prev_hash": rec["prev_hash"],
            "timestamp": rec["timestamp"],
            "action": rec["action"],
            "serial": rec["serial"],
            "subject": rec["subject"],
            "time_source": rec["time_source"],
        }
        blob = json.dumps(payload, ensure_ascii=False, separators=(",", ":")).encode()
        assert hashlib.sha256(blob).hexdigest() == rec["hash"], f"line {n}: hash"
        prev = rec["hash"]
print(f"OK: {n} audit records, tip={prev}")
```

输出的 `tip` 即链尾哈希，应抄录到独立离线介质作为外部锚点（见 [security-model.md](security-model.md#审计日志)）。

## su / initgroups 回归

`CONFIG_NET=n` 曾导致 `su`/`id` 异常（根因与补丁见 [design.md](design.md#musl-nscd_query-补丁enosys-问题)）。回归检查：

```text
# id caos
uid=1000(caos) gid=1000(caos) groups=1000(caos)          # 仅一个组
# su -s /bin/sh caos -c 'id'; echo RC=$?
uid=1000(caos) gid=1000(caos) groups=1000(caos)          # RC=0
# su -s /bin/sh caos -c 'caos-ca -V'; echo RC=$?         # RC=0
# echo exit | su -s /bin/sh caos; echo RC=$?             # 交互形式 RC=0
```

检查点：补充组集合、HOME（`/mnt/ca-data`）、uid/gid 切换正确；`-c` 单命令与交互 shell 均可用；`S20caos-ca` 的 `su ... -c "caos-ca verify"` 不因 `su` 失败而误报完整性校验失败。
