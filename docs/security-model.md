# 安全模型

本章描述 CAOS 的安全契约与边界。漏洞报告渠道见 [SECURITY.md](../SECURITY.md)。

威胁模型前提：设备处于受控物理环境；根文件系统只读 squashfs；CA 数据位于 LUKS2 加密分区；`caos-ca` 以非特权 `caos` 用户运行；设备物理隔离且无网络（气隙）。

## 气隙契约

内核层面：`CONFIG_NET`、`CONFIG_INET`、`CONFIG_IPV6`、`CONFIG_PACKET` 全部关闭（`CONFIG_NET=n` 后依赖项被 Kconfig 隐藏，最终 `.config` 中网络启用符号数量为 0）；`CONFIG_MODULES=n`。

用户态层面：

- 不含 OpenSSH、curl、wget、iproute2、net-tools、WPA supplicant、DHCP 包；
- `busybox.fragment` 关闭 `ip`、`ifconfig`、`ping`、`wget`、`nc`、`route`、`telnet`、`tftp`、DHCP、DNS 查询等网络 applet；
- `ifupdown-scripts` 显式关闭（不安装 `/etc/init.d/S40network` 和 `/etc/network/interfaces`）；
- `post-build.sh` 在打包前再次查找这些命令，发现即失败。

复验方法（构建期 `manage.sh verify` 会自动执行）：

```bash
grep -n '^# CONFIG_NET is not set$' output/build/linux-6.18.55/.config
grep -n '^# CONFIG_MODULES is not set$' output/build/linux-6.18.55/.config
grep -n '^CONFIG_STRICT_KERNEL_RWX=y$' output/build/linux-6.18.55/.config
grep -n '^CONFIG_RANDOMIZE_BASE=y$' output/build/linux-6.18.55/.config
```

运行中的系统可辅助检查：

```bash
# CONFIG_NET=n 时网络栈与外设不存在；以下命令预期没有正常网络设备
cat /proc/net/dev 2>/dev/null || echo "no /proc/net"
ls /sys/class/net 2>/dev/null || echo "no network class"
```

镜像内容检查见 [verification.md](verification.md)。

## CA 文件完整性

`init`/`sign`/`revoke` 后，`integrity.json` 记录静态 CA 文件的哈希；`verify` 会重新计算并与清单比较。此外 `verify` 会用成熟 crate（`x509-parser` + `ring`）验证 X.509 证书链、中间 CA 私钥与中间证书匹配，以及已签发证书的哈希/序列号/签名。

完整性清单本身没有用根密钥签名（根密钥需要口令，不应在每次只读校验时解锁）。它的安全边界是：检测意外损坏和普通篡改；如果攻击者拥有 `/mnt/ca-data` 的写权限，可以同时改写文件和清单。审计哈希链同样需要外部锚点才能防止"删除整个尾部后重新构造前缀"。生产环境应定期把 `verify` 输出与审计日志尾部哈希带到离线记账/见证系统中。

## 私钥保护

- 根 CA 私钥只在 `init` 期间存在，落盘前用 Argon2id + ChaCha20-Poly1305 封装，文件 `0600`。
- 中间 CA 私钥位于 LUKS2 保护的 ext4 中，文件 `0600`，所在目录 `0700`；历史 `ca` 记录的终端私钥同样保留在该分区。
- 程序启动时：
  - `prctl(PR_SET_DUMPABLE, 0)`；
  - 将 `RLIMIT_CORE` soft/hard 设为 0；
  - `umask 077`。
- 程序持有私钥 PEM 的秘密缓冲区通过 `mlock(2)` 防止换出，`Drop` 时先 `zeroize` 再 `munlock`；`rcgen::KeyPair` 使用其 `zeroize` feature 并在 `Zeroizing` 中管理。
- 系统禁用 Linux swap：内核 `CONFIG_SWAP=n`，`swapon`/`swapoff` 系统调用不存在，匿名内存页不会被换出到交换设备、交换文件或 zram，hibernation（挂起到磁盘）依赖 SWAP 也一并不可用。这保证内核不使用交换空间，但不是完整的内存保密保证：程序主动写文件等路径仍会把数据写入存储，`mlock` 等缓冲区保护仍作为纵深防御保留（复验见 [verification.md](verification.md#内核配置)）。
- 根 CA 口令、Argon2 派生密钥使用 `zeroize::Zeroizing`。
- 程序不使用 `unwrap()`/`expect()` 处理用户输入、文件 IO 或密码学错误（单元测试代码除外）。

`CAOSPUBLIC`（p4）是未加密的 FAT32 交换分区，与 Linux swap 交换空间无关。它是这台设备与外界交换数据的唯一渠道：CSR 从这里进入，签发结果与 `export` 导出的证书从这里离开。p4 只承载 CSR 与公开证书，任何时刻都不含私钥。

- `caos-ca export` 只读取 `db/issued/<serial>.crt` 并写入目标路径；既不读取也不写出任何 `.key`，写入失败时清理已写入的文件，不留半截证书。
- `key_source` 为 `csr` 的证书私钥在申请方手里；历史 `ca` 记录的私钥仍留在 CA 数据库中。`export` 不读取任何终端私钥。
- `sign` 追加 `sign-csr` 记录；`export` 不写审计链（历史审计链中可能仍有 `export-key` 记录）。
- FAT32 不承载 Unix 权限，分区内容的可见范围由挂载选项（`uid/gid=1000`、`umask=0077`）与介质管控实现：介质离开受控环境前清理已取走的证书副本。
- CA 私钥（根、中间）只在 LUKS2 数据分区中，`export` 不会导出它们；不要把 CA 私钥、LUKS 口令或根私钥口令写到 p4。

## 审计日志

格式为每行一个 JSON 对象：

```json
{"prev_hash":"...64 hex...","hash":"...64 hex...","timestamp":"RFC3339","action":"init|sign-csr|revoke","serial":"...","subject":"...","time_source":"system_clock"}
```

当前代码只追加 `init`、`sign-csr`、`revoke` 三种动作；历史审计链中可能还有更早的动作（如 `issue`、`export-key`），`verify` 对它们照常校验哈希链接、时间戳与来源。

哈希输入是固定字段顺序的紧凑 JSON：

```text
prev_hash, timestamp, action, serial, subject, time_source
```

对 UTF-8 字节做 SHA-256 得到 `hash`。首条记录的 `prev_hash` 是 64 个 `0`。审计文件以 `O_APPEND` 打开，程序从不截断或重写它；每次写入后 `fsync`。写入前会重新校验整条链，链损坏时拒绝追加。

`caos-ca verify` 是官方校验方式；独立复核（例如把日志复制到工作站后用 Python 重算链）的方法见 [verification.md](verification.md#独立复核审计链)。

需要长期可信地保存审计证据时，应定期把链尾 `tip` 和 `verify` 结果抄录到独立的离线记录介质。

## 其他运行期加固

- 内核 `CONFIG_STRICT_KERNEL_RWX=y`、`CONFIG_RANDOMIZE_BASE=y`、`CONFIG_STACKPROTECTOR_STRONG=y`、`CONFIG_HARDENED_USERCOPY=y`；
- 根文件系统 squashfs 只读，fstab 中 `CAOSROOT` 以 `ro` 声明；不执行 rootfs 的 rw remount；
- CA 工具以 `caos` 用户运行，不使用 root；
- 控制台 root 账号的访问安全见 [design.md](design.md#已知限制)（root 密码默认空是已知限制）。
