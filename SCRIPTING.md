# SCRIPTING.md — Scope2000 实验自动化脚本编写指南

本文是 Scope2000 内置脚本系统(Script Runner)的权威规范,**面向为用户编写自动化脚本的
AI Agent 与操作者本人**。写任何实验脚本之前,先完整读一遍本文。

脚本语言是 **Python 3.10+**,用的是用户本机安装的 Python——Scope2000 不自带解释器。
第一次使用前在 **Settings › Script Runner** 里选一个本机 Python,点 **Create environment**:
Scope2000 会用它在本地数据目录(`%LOCALAPPDATA%\scope2000\python-env`)建一个专用虚拟环境,
脚本在里面运行,pip 包也只装在里面,用户自己的 Python 不会被改动。脚本本身
**不需要任何 pip 包**;要在脚本里做数据分析时,再到同一页安装 numpy 等(可配置 pip 镜像)。

脚本通过菜单栏 `</> Script` 按钮打开的 Script Runner 浮窗(无阴影弹窗,后台波形保持可见)
编辑。第一次点 **▶ Run** 只会把按钮武装为 **CONFIRM RUN**,须在 3 s 内再次点击才真正上机执行。

**只有一种运行模式:真跑。** 没有 Dry Run。语法错、变量名不在设备的描述符目录里、
API 函数名拼错——这些**边打字边查**(用环境里的 Python 做静态检查):出问题的行在编辑器里
标红,状态栏给出 `line 12: unknown variable 'iq_refX'`;可疑但能跑的写法(如 `time.sleep`)标黄。

**API 的设计原则:简易脚本服务低代码用户,不自创语言。** 所有 Scope2000 提供的名字都以
**`v2k_` 开头**,一眼就能和 Python 自带的、脚本自己定义的区分开。设备变量用**句柄**操作
(见 §5),脚本里的普通值就是普通 Python 变量。等待用毫秒(`v2k_wait_ms`,嵌入式惯例),
统计仿 polars(`c[iq_fb].mean()`),门限就是普通 `if ...: v2k_abort(...)`。
采集就是抓屏:**`v2k_capture()` 抓 Wave 视图的当前内容**,不启动采集、不等待、
不改任何设置(触发是操作员的,脚本不碰),什么时候抓由脚本自己 `v2k_wait_ms()` 决定,
`.save_csv(name)` 才落盘。

**脚本跟着项目走,每个项目一个 `script.py`**:

- 项目绑定了 CCS 工程:`<CCS 工程目录>/.scope2000/script.py`(跟固件源码在一起,可以进 git);
- 没绑定:项目工作区目录里的 `script.py`(`%APPDATA%\scope2000\projects\<项目名的十六进制>\`)。

Script Runner 空闲时状态栏显示当前脚本的完整路径。窗口里没有 Open / Save / Reload——
编辑停手约 0.7 s 后自动落盘,开跑前、退出时也各强制落一次;外部(Agent)改了这个文件,
Scope2000 1 s 内自动重载。**Agent 要改脚本,就直接改这个文件。**
同目录下还有一份 `v2k.py`(Scope2000 自动维护的 API 定义):脚本第一行写
`from v2k import *` 可让 VS Code 补全和跳转——这一行可写可不写,运行时名字总是可用。

Script Runner 窗口只有一个视图(仿 VS Code 调试):编辑器本身就是进度显示——
正在执行的那一行高亮 + 左侧蓝色标记,当前 `v2k_step()` 所在行淡色底,失败行留红底,
下方一条状态栏给出 `[第几步] 步骤名 — 当前操作 · 剩余时间`。

---

## 1. 职责分层

| 层 | 位置 | 职责 |
|---|---|---|
| 脚本 (`.py`) | 项目的 `script.py` | **计划本身**:写参数、等待、抓取、门限(普通 `if` + `v2k_abort`)、记录,以及中止时的撤注入序列 `v2k_on_abort` |
| 操作员 | Wave 面板 + Script Runner 窗口 | **采集的主人**:pane 内容、prescaler/记录点数、Stream/Capture、触发源/电平/沿/pre-trigger、起停都由人设定;然后读脚本、点 ▶ Run、随时 Pause / **ABORT** |
| 固件 | 设备上 | 过流等**快速保护的唯一执行者**,不依赖上位机。上位机不做后台监视——秒级轮询不是保护,只会造成"有保护"的错觉 |

脚本的写入走和 Variable Controller **完全相同**的路径:只能写 parameter 变量,
受项目安全状态(项目与固件不匹配时禁止写参数)和设备能力(CAL)约束。
脚本写入没有额外的白名单/范围层——**脚本文本就是被审查的对象**。

脚本**永远不能**做的事:连接/断开、用户系统 Start / Stop / Clear Fault、电流传感器零点
标定与写 Flash、起停采集、改触发设定、改 Voltage Protect。这些始终由人操作——
Voltage Protect 联锁照常生效,脚本绕不过它。

**Python 不是沙箱。** 脚本技术上能读写文件、联网、打开串口。"脚本只通过 `v2k_` API
接触设备"是**审查规则**:审脚本时,凡是 `serial`、`socket`、`subprocess` 等直接访问
硬件或外部进程的代码,一律不放行。

## 2. Agent 工作流

为用户编写一次自动化实验时,按此顺序:

1. **查变量名**:Scope2000 的 Variable List 里列的就是设备上报的描述符目录(用户变量 +
   `v2k_` 开头的平台变量)。脚本里的名字必须**逐字符一致**。只有 parameter 可写。
2. **写脚本**:直接写项目的 `script.py`(路径见上;Script Runner 状态栏有完整路径)。
   开头先用 `v2k_var(...)` 声明要用到的全部设备变量,再声明 `v2k_on_abort([...])`
   撤注入序列。**脚本内容一律用英文/ASCII**(注释、step 名、confirm/abort 消息)——
   界面字体没有中文字形,中文在编辑器和 console 里全部显示为方块。
   写完不用让用户点任何按钮:Scope2000 1 s 内自动重载(除非用户正在窗口里打字,
   或正有 run 在跑——那时不会替换脚本)。需要留存历史版本就另存一份,
   项目的 `script.py` 始终是"当前要跑的那一份"。
3. **确认编辑器没有红行**:语法错、未知变量名、拼错的 `v2k_` 函数名会在写入后约 1 s 内
   标红,状态栏出 `line N: ...`。有红行说明这一版必定跑不完,先改掉。黄行是提醒(能跑)。
   变量名检查需要设备已连接(描述符目录来自设备)。
4. **用户点 ▶ Run,再点 CONFIRM RUN**(确认按钮 3 s 后自动复原)。
   运行中编辑器锁定只读并高亮当前执行行,状态栏显示
   `[3] 步骤名 — 当前操作 · 剩余时间`,编辑器底边一条细进度线走 wait 的进度,
   Notice 级日志同时进主状态栏。
5. **事后分析**:数据在 data_dir(默认 `<项目目录>/captures/`,项目目录 = CCS 工程目录或
   工作区目录):每次 `.save_csv()` 一个 CSV,外加一张 `run_log.csv` 运行记录表。

## 3. 中止与 `v2k_on_abort`

**中止路径**(任一触发,全部会执行脚本声明的 `v2k_on_abort` 写序列):
ABORT 按钮、`v2k_abort()`、脚本里任何未捕获的异常(含语法错)、运行期撞上未知变量名或
只读变量、`.save_csv` 存盘失败、参数提交未被设备确认、断连(此时无法发写序列,
只剩设备侧保护)、描述符目录被替换、关闭程序。

**中止就是结束 Python 进程。** Scope2000 不会"请"脚本停下:ABORT 后约 50 ms 内进程
(连同它启动的子进程)被直接结束,哪怕脚本正卡在一段纯 Python 计算里。`v2k_abort()` 同理——
`try/except`(包括裸 `except:`)吞不掉它,`finally` 也不会执行。撤注入写序列由
Scope2000 执行,不依赖脚本配合。

```python
# Declare at the top of the script. Runs only on abort, never on success.
iq_ref = v2k_var("iq_ref")
id_ref = v2k_var("id_ref")
v2k_on_abort([
    (iq_ref, 0.0),
    (id_ref, 0.0),
])
```

写序列按声明顺序**暂存后在一次参数提交里生效**(Viewer2000 的参数事务语义:要么全部
生效,要么都不生效)。只收可写的 parameter 句柄。不声明则中止时只停脚本、不写任何变量,
console 会给出 Warn 提示。项目安全状态禁止写参数时,写序列也发不出去(console 报错)。

## 4. 运行模型与时序语义

- 所有 `v2k_` API 都是**阻塞式**的,脚本自上而下执行。Abort 的响应 ≤ 50 ms(任何时候),
  **Pause** 在下一次 `v2k_` 调用时生效(纯 Python 计算不会被 Pause 打断)。
- `v.write(x)` = 暂存 + 提交一个参数,**等设备确认提交后才返回**;5 s 内没确认 → run 中止。
- `v.read()` = 发一次读请求,等设备回包(串口上通常几十 ms)。读到的是"设备现在的值",
  不是缓存。**读多个变量时用 `v2k_read(...)`**,一次请求一起读回(每次请求最多 32 个变量,
  超出时自动分批)。快信号仍然用 capture 统计,不要靠循环 `.read()` / `v2k_read()`。
- 采集归操作员:脚本只读视图,不起停采集,也不在 run 结束时"恢复"任何波形设置
  (面板显示什么,设备就在跑什么)。
- **不要用 `time.sleep()`**:它能被 ABORT 结束,但不能 Pause、没有进度线、状态栏也不显示
  在等什么。等待一律用 `v2k_wait_ms()`(静态检查会把 `time.sleep` 标黄)。
- `print()` 进 console(Info 级);未捕获异常的 traceback 进 console(Error 级),
  出错行在编辑器里标红。

### capture 机制:抓屏,就这么简单

**`v2k_capture()` = 把 Wave 视图当前的内容抓一份下来。** 你在屏幕上看到什么,它就抓什么:

```python
v2k_wave_prescaler(10)       # panel field: one sample every 10 control ticks
v2k_wave_record_pts(4000)    # panel field: 4000 x sample period

iq_ref.write(4.0)
v2k_wait_ms(2500)            # wait for a full new record — your call
c = v2k_capture()            # grab what is on screen (no start, no wait, no settings)
c.save_csv("iq_4A")          # only this writes a file
```

- **不做任何时序推断**:capture 不会启动采集、不会等下一轮、不会超时。面板是空的
  就抓个空的回来(console 出 Warn)。**什么时候抓,全靠脚本自己 `v2k_wait_ms()` 安排。**
- **采集是操作员的**:Stream / Capture、触发源/电平/沿/滞回、pre-trigger——面板上是什么
  就是什么,脚本一个字段都不碰。开跑前把采集起起来。
- 脚本能改的只有面板上那两个记录参数:`v2k_wave_prescaler(n)`(1..=10000,采样周期 =
  n ÷ 控制频率)、`v2k_wave_record_pts(n)`(1..=65535,且不超过设备 scope 环形缓冲在当前
  通道数下能放下的点数)。写进去的就是面板显示的;采集正在跑时会像手动改这两栏一样
  自动重启一次(重启后要等一整条新记录才有完整数据)。被夹紧时 console 出 Warn,
  并报告实际的采样周期和记录时长。
- 通道 = 当前 Time Series pane 里的变量集合,脚本不指定通道。`c[var]` 找不到通道
  会中止 run,这本身就是对 pane 配置的校验。
- `c.samples` / `c.duration` 是这份抓取的实际点数与时间跨度(不是理论值)。
- **落盘是单独一步**:`c.save_csv(name)` 把**这一次** capture 的内容写盘,
  **在脚本线程里同步写**,返回完整路径;写失败当场中止 run。不调用就不写文件。
- **抓早了就是旧数据**。改完变量至少等一整条记录(记录点数 × 采样周期 + 余量)再抓;
  改了记录参数导致重启的,也要按新记录长度重新等。宁可多等。

## 5. API 参考

数值参数同时接受整数与浮点(含 numpy 数值)。

### 为什么设备变量要用句柄

脚本里有两种"变量":Python 自己的变量(循环序号、常量、统计结果),和设备上的变量。
设备变量**一律通过句柄操作**:

```python
iq_ref = v2k_var("iq_ref")      # name checked against the descriptor catalog, here and now
iq_ref.write(4.0)               # explicit parameter write (waits for the commit)
v = iq_ref.read()               # explicit fresh read
```

- 名字只出现一次(声明处),整个脚本的"硬件清单"集中在开头,审查一目了然。
- `v2k_var("...")` 当场核对描述符目录:名字错了 run 就停在这一行,**在任何写入发生之前**;
  字面量名字打字时就被标红。句柄的 `.writable` 告诉你它是不是 parameter。
- 写和读都是显式的方法调用——不会出现"给一个看起来像局部变量的东西赋值,
  其实是在写设备",也不会让一次设备往返看起来像免费的属性访问。
- 带点号的名字(`v2k_adc.voltage.vt1`)直接写字符串,不需要任何转义。

### 流程与进度

| 函数 | 说明 |
|---|---|
| `v2k_step(name)` | 开始一个命名步骤。**每个实验单元一个 step**(见 §7):状态栏计数 `[i]`、清单 tooltip 一行、console Notice 一条,该行在编辑器里被标为当前步骤。可选 |
| `v2k_wait_ms(ms)` | 阻塞等待,**毫秒**。可 Pause,状态栏倒计时 |
| `v2k_elapsed_s() -> float` | 距脚本开始的秒数 |
| `v2k_confirm(msg)` | 挂起脚本,编辑器上方弹出黄色横条,操作员点 Continue 继续 / Abort run 中止。无超时 |
| `v2k_abort(msg)` | 中止 + `v2k_on_abort`,**不可被 try/except 吞掉** |
| `v2k_on_abort([(var, value), ...])` | 声明中止写序列(§3)。`var` 必须是可写的 `v2k_var(...)` 句柄。放脚本开头 |
| `print(x)` / `v2k_notice(msg)` / `v2k_warn(msg)` | 写 console(Info / Notice / Warn;Notice 会顶到状态栏) |

### 变量

| 写法 | 说明 |
|---|---|
| `v = v2k_var(name)` | 设备变量句柄。未知名字 → 中止 run(在这一行) |
| `v.writable` | 是否 parameter(可写) |
| `v.write(value)` | 写参数(按线上类型转换),等设备确认提交后返回。只读变量 / 项目安全状态禁止 → 中止 run |
| `v.read() -> float` | 一次新鲜读取,返回设备当前值 |
| `v2k_read(vars)` | 批量读取:多个 `v2k_var(...)` 句柄合并在一次读请求里读回。传 `dict` `{k: var, ...}` 返回同键的 `dict[k, float]`;传列表/元组/生成器,或多个位置参数 `v2k_read(v1, v2)`,返回同序的 `list[float]` |
| `v.wait_range_ms(lo, hi, timeout_ms) -> bool` | 约 20 Hz 反复读取直到值进入闭区间;超时返回 `False`(不中止,自行 `if not ok: v2k_abort(...)`) |
| `v.name` | 句柄对应的描述符名 |

### 波形采集

| 函数 | 说明 |
|---|---|
| `v2k_wave_prescaler(n)` | 设 prescaler(1..=10000):每 n 个控制周期采一个点。写的就是 Wave 面板那一栏 |
| `v2k_wave_record_pts(n)` | 设记录长度,点数(1..=65535,受设备环形缓冲限制)。时长 = 点数 × 采样周期,console 会回报 |
| `v2k_capture() -> Capture` | 抓 Wave 视图的当前内容,立即返回。不启动/不等待/不改设置,**不写文件** |

**Capture 对象**(polars 风格):

```python
c = v2k_capture()
c[iq_fb].mean()       # channel statistics: .min() / .max() / .mean()  (iq_fb = v2k_var(...))
c[iq_fb].values()     # every sample as a list (fetched on demand, for numpy etc.)
c.times()             # sample times in seconds (trigger-relative)
c.samples             # number of samples (int)
c.duration            # measured record length (float, s)
c.channels            # names of the captured variables
c.save_csv(name)      # write THIS capture to <data_dir>/<name>.csv, returns the path
```

`c[var]` 用句柄索引;变量不在 Time Series pane 里 → 中止 run。抓到的是空视图时,
`.min()` 等统计会抛 `ValueError`——宁可报错,也不让门限拿着一个空值悄悄通过。

**文件名规则**:相对 data_dir,可含 `/` 子目录,禁止绝对路径与 `..`;
不以 `.csv` 结尾就自动加 `.csv`(所以 `iq_4.0A` 这种带小数的名字是安全的)。

**文件名就是普通 Python 字符串,格式化只有一种写法:f-string。**

```python
c.save_csv(f"iq_{iq_ref.read():.1f}A_r{r}_{v2k_timestamp()}")
```

- 设备上的量先 `.read()` / `v2k_read()` 成 Python 值再放进 f-string(真实回读,不吃缓存)。
- GUI 里 Ultra Fast Snapshot 输入框的 `${变量名:.2f}` 模板**不在脚本里展开**。
  `.save_csv()` 的名字里出现 `${` 会被拒绝(`ValueError`,静态检查也会标红);
  `f"x_${level}A"` 这种多写了 `$` 的 f-string 同样标红——否则 `$` 会原样进文件名。

### 状态查询

| 函数 | 说明 |
|---|---|
| `v2k_connected()` / `v2k_system_running()` -> bool | 连接状态 / 用户系统是否 RUNNING。脚本开头 `if not v2k_system_running(): v2k_abort("not RUNNING")` 是好习惯 |

**没有后台守护函数。** 快速保护只存在于固件;秒级慢量需要看护时,在循环里显式
`.read()` + `if ...: v2k_abort(...)`,行为一目了然。

### 数据输出

| 函数 | 说明 |
|---|---|
| `v2k_set_data_dir(path)` | 设输出目录(相对路径基于项目目录)。默认 `<项目目录>/captures`,也可点状态栏的 Output 路径按钮选 |
| `v2k_data_dir() -> str` | 当前输出目录 |
| `v2k_log_run(**fields) -> int` | 向 `<data_dir>/run_log.csv` 追加一行,返回 run_id。自动前缀 `run_id, time` 两列;**字段集与顺序在整个文件生命周期内必须一致** |
| `v2k_timestamp() -> str` | 本地时间 `YYYYMMDD_HHMMSS`,用于文件名 |

### capture CSV 格式

首列 `trigger_time_s`(秒,相对触发点),之后每列一个变量(按名字母序)。与手动
CSV 导出的格式一致。

**本文就是当前 API 的全部。** 写脚本前以本节为准。

## 6. Python 注意事项

- 标准库随便用;第三方包要先在 Settings › Script Runner 里装。
- 脚本所在目录在 `sys.path` 里,同目录的辅助模块可以直接 `import`。
- 缩进用 4 个空格。编辑器里 Tab = 4 个空格、Shift+Tab 反缩进、回车保持缩进
  (冒号结尾自动多缩一级)。
- `input()` 不可用(stdin 已被 Scope2000 占用);人工确认用 `v2k_confirm()`。

## 7. 进度可读性约定(必须遵守)

- **一个 step = 一个不可分的实验单元**,粒度以"失败后从哪重跑"为准。
  批量脚本必须写 `v2k_step()`,名字带关键参数(`f"iq {level:.1f} A"`)。
- 高亮语义:**当前执行行**(蓝底 + 左侧蓝条)、**当前 step 行**(淡底)、
  **失败行 / 静态检查报错行**(红底)、**静态检查提醒行**(黄底)。
- 状态栏 hover 出已跑过的步骤清单(✓ / 当前 ▶ / ✗ 加各自实际耗时)。
- 需要人眼确认的节点用 `v2k_confirm()`,不要用长 `v2k_wait_ms` 碰运气。

## 8. 完整示例

`scripts/example_iq_ladder.py`(仓库内模板,不是运行的那份)演示了一个 q 轴电流参考阶梯:
声明句柄 → `v2k_on_abort` → 入口门限 → 设记录参数 → 逐级"写参考 → 等稳定 + 一整条记录 →
`v2k_capture()` → 均值门限 → `.save_csv()` → `v2k_log_run()`"。
**变量名是占位符,搬用前换成自己固件的描述符名。跑之前采集要先起来。**

## 9. 常见坑

1. **变量名拼写**:必须与描述符目录完全一致。拼接出来的名字静态查不到。
2. **写了只读变量**:只有 parameter 可写,其它变量 `.write()` 直接中止 run。用 `v.writable` 查。
3. **项目与固件不匹配**:项目安全状态禁止写参数时,任何 `.write()` 都会中止 run——先在
   Project 面板解决匹配问题。
4. **采集没起 / pane 没拖变量**:capture 抓到的是空的,统计抛 ValueError;`c[var]` 找不到
   通道会中止 run。
5. **忘写 `v2k_on_abort`**:ABORT 后参数停在中止瞬间的值。
6. **抓早了**:改完变量马上 `v2k_capture()`,抓到的是旧记录。至少等一整条记录。
7. **记录点数被夹紧**:通道多时设备环形缓冲放不下那么多点,console 会报实际值,
   按实际记录时长等待。
8. **忘了 `.save_csv`**:capture 只抓不存。
9. **`time.sleep`**:不能 Pause、没有进度;一律 `v2k_wait_ms`。
10. **在文件名里写 `${...}`**:脚本不展开模板,用 f-string。
11. **运行中描述符目录被替换**(重连到新固件):脚本会被中止,这是特性不是 bug。
12. **脚本里写中文**:界面字体无 CJK 字形,全变方块。
13. **Python 环境坏了**(升级/卸载了建环境用的那个 Python):到 Settings › Script Runner 点
    **Recreate environment**,已装的包会自动重装。
14. **循环里逐个 `.read()` 读十几个变量**:每次都是一次往返请求。改用
    `v2k_read([...])` 或 `v2k_read({k: v, ...})` 一次读完。
