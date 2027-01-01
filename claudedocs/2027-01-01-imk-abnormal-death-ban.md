# IME が「追加済みなのに打てない」— imklaunchagent 異常終了カウントによる BAN の調査

> 2027-01-01。「再インストール後、日本語がまったく打てない。入力ソースには ぬこIME が居るし、
> ソース切替も効かない」という症状の調査記録。一次／二次ソースの区別と、復旧・予防の方針。

## 症状（実機）

- NukoIME は入力ソースに**有効なまま存在**（System Settings の GUI で確認）。
- どのアプリでも日本語が打てない。何も表示されない。
- **no-logout の回復手段が全滅**：
  - 入力ソースの切替（ことえり等 → ぬこIME）→ 効かない
  - 特定 PID の `kill` → respawn するが効かない
  - `pkill -x imklaunchagent`（後述モードA向け）→ 効かない
  - `TISRegisterInputSource`（再登録、戻り値 0＝成功）→ 効かない

## 切り分けで分かった実測事実

| 確認項目 | コマンド | 結果 |
|---|---|---|
| IME 本体プロセスは生きているか | `pgrep -l NukoIME` / `ps -o etime= -p <pid>` | 生存・ELAPSED 約39分で**安定**（crash-loop なし） |
| IME 本体のクラッシュレポート | `ls ~/Library/Logs/DiagnosticReports/NukoIME-*.ips` | **0 件** |
| （紛らわしい）`nuko-*.ips` は何か | `.ips` の procName/parentProc | `nuko` **CLI**（親 zsh、coalition=claudefordesktop）＝検証で叩いた CLI の debug panic。IME 本体とは無関係 |
| 入力ソースは本当に無効化されたか | System Settings の GUI | **有効（ぬこIME 表示あり）** |

→ **「クラッシュ」でも「入力ソースから消えた」でもない**（両方 ruled out）。

### ⚠️ `defaults read` は信用しない（cfprefsd キャッシュで古い）

調査中、`defaults read com.apple.HIToolbox AppleEnabledInputSources | grep -i nuko` が**空**を返したため、
一度「OS アップデートで入力ソースから消えた」と推定してしまった。**これは誤り**。GUI には ぬこIME が
居た。`defaults read` は cfprefsd がキャッシュした値で、**GUI（System Settings）が正**。
HIToolbox の有効ソース判定に `defaults read` を使ってはいけない。

## 原因の最有力推定：imklaunchagent の異常終了カウントによる BAN

上記（有効・プロセス健全・クラッシュ無し・no-logout 回復が全滅）に最も整合するのは、
**imklaunchagent が持つ「入力メソッドごとの異常終了カウント」による BAN** という挙動。

- 入力メソッドが **30 分以内に 11 回**異常終了すると、imklaunchagent が
  `com.apple.inputmethodkit.abnormaldeath` をブロードキャストし、**以後すべての稼働アプリがその IME を拒否**する。
- BAN 状態は**各アプリプロセス側**に保持される（だから IME 本体プロセスが健全でも拒否される）。
- **再インストール・アップグレード・バンドル変更では消えない**。
- **ログアウト／再起動でのみ解除**される。
- **クラッシュ・SIGTERM・exit(0) はすべてカウントされる**。**SIGKILL（signal 9 による終了）だけがカウントされない**。

### ソースの区別（重要）

- **二次ソース（Apple 一次ソースではない）**：上記カウント機構の記述は
  [msime PR #11231](https://github.com/metasequoiaime/msime/pull/11231) による。
  「11 回 / 30 分」「SIGKILL だけ非カウント」「ログアウトでのみ解除」はここ由来。
- **ログでの事象断定はできていない**：該当ログ（`log show` の abnormaldeath ブロードキャスト）は
  事象から約1日経過で期限切れ。∴ **「全証拠に矛盾なく当てはまる最有力推定」**であって、
  このインシデントが BAN だと**ログで確定はしていない**。
- ただし **no-logout の手を出し切って全滅した事実自体**が BAN の傍証（BAN は各アプリ側に保持＝
  IME 側を何しても消えない）。

## 2 つの失敗モードを混同しない

| モード | 症状 | 原因 | 復旧 |
|---|---|---|---|
| **A: 古い launch マッピング** | 再インストール（上書き）直後に繋がらない。status=-50 など | imklaunchagent の launch マッピングが stale | `pkill -x imklaunchagent` + ソース再選択（**ログアウト不要**）。ソース: [TriFecta PR #3](https://github.com/chriscco/TriFecta/pull/3) |
| **B: 異常終了 BAN** | 有効・健全なのに全アプリが拒否。no-logout 全滅 | 30分内11回の異常終了カウント | **ログアウト／再起動でのみ解除**（msime #11231）。imklaunchagent 再起動では消えない |

今回は A を試して効かなかった → **B（BAN）が最有力**。

## 復旧（今回）

- no-logout の手（ソース切替・PID kill・imklaunchagent 再起動・TISRegisterInputSource）は出し切った。
- **BAN は再起動／ログアウトでのみ解除**（二次ソース）。→ **今回は再起動が現実的な確実復旧**。
- 制約：メンテナは**開発中はログアウトできない**（作業が止まる）。= この「都度ログアウト」運用は
  ことえり・Google 日本語入力・ATOK では発生しない。だから**復旧を強いるのでなく、
  そもそも BAN に入れない「予防」が本丸**。

## 予防（本丸）：開発の再起動でカウントを積み上げない

カウントされるのは「クラッシュ・SIGTERM・exit(0)」。開発中にカウントが積み上がる主因は
**install.sh の `killall`（SIGTERM）による意図的な再起動**。これを**非カウント終了（SIGKILL 相当）**に変える。

設計（msime のアプローチに倣う）：

1. NukoIME が起動時に **SIGTERM を捕捉**するハンドラを入れる（`app.run()` の前）。
2. SIGTERM を受けたら **遅延保存（#278 の `flush_pending_saves`）を先に flush** して学習を失わない。
3. その後 **自プロセスに SIGKILL**（`raise(SIGKILL)`）→ 終了ステータスが signal 9 ＝**非カウント**。

これにより、install.sh は従来どおり `killall`（SIGTERM）のままでよい（= **install.sh は変更不要**。
外から `kill -9` にすると flush を飛ばして遅延学習を失うので、むしろ SIGTERM を内部で変換する方が安全）。

### 未解決・要検証（推測を残さないため明記）

- **exit status 9 の厳密な条件**：「exit code 9」なのか「signal 9 による終了」なのかは二次ソースで曖昧。
  msime は `raise(SIGKILL)` を採る→これに倣う（= wait status が「signal 9 で終了」）。Apple 一次ソースでの裏取りは未了。
- **SIGTERM ハンドリングの実装手段**：signal handler 内で flush（ロック・ファイル I/O）は async-signal-unsafe。
  → GCD の signal source（`dispatch2`）か、`sigwait` 専用スレッド経由でメインキューに flush を投げる形にする（signal context で I/O しない）。`flush_pending_learning_saves` は thread_local エンジン＝**メインスレッド専用**なので、flush はメインキューで走らせる必要がある。
- **実機 smoke 必須**：nuko-macos の終了処理＝IMK ライフサイクルに触れる。復旧（再起動）後に install → 実打鍵で
  「打てる」「再インストールを 11 回以上繰り返しても打てなくならない」を確認するまで **v は上げない**。

## 診断コマンド早見

```bash
# IME 本体が生きているか・安定か
pgrep -l NukoIME
ps -o pid=,etime=,comm= -p "$(pgrep -x NukoIME | head -1)"

# クラッシュレポート（NukoIME 本体のみ。nuko-*.ips は CLI なので別物）
ls -lt ~/Library/Logs/DiagnosticReports/ | grep -i nuko

# モードA（stale マッピング）向け。ログアウト不要。BAN(モードB)には効かない
pkill -x imklaunchagent

# 入力ソースの有効判定は GUI（System Settings > Keyboard > Input Sources）が正。
# `defaults read com.apple.HIToolbox AppleEnabledInputSources` は cfprefsd キャッシュで古いことがある
```

## 参考ソース

- [msime PR #11231](https://github.com/metasequoiaime/msime/pull/11231) — 異常終了カウント機構（11回/30分・SIGKILL非カウント・ログアウトで解除）【二次】
- [TriFecta PR #3](https://github.com/chriscco/TriFecta/pull/3) — モードA向け `pkill -x imklaunchagent`【二次】
- [Chime v0.7.2](https://github.com/tyrchen/chime/releases/tag/v0.7.2) — imklaunchagent + TextInputMenuAgent をログアウト無しで refresh する例【二次】
- 関連：install.sh の既存コメント（respawn ~7s、手動 `open` 禁止、Apple DTS FB23026482）、memory `nuko-ime-install-reregister` / `nuko-ime-never-manual-open-ime`
