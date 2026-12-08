# coverage 評価セット (rare 語彙の被覆測定) — #231 の土台

作成: 2026-12-08 / 対象: nuko-ime / 関連: [[nuko-ime-accuracy-bench]] /
[`2026-11-22-mozc-vocab-blend-result.md`](2026-11-22-mozc-vocab-blend-result.md)

## なぜ作ったか

精度 KPI (CLAUDE.md「⭐変換品質は『潰した感』でなく nuko eval の数値で進める」) の**土台**。
2026-11-22 の Mozc 語彙ブレンド実測で分かったこと: **ranking 用 Golden (`eval/golden.tsv`,
31 件・常用語) だけでは「語彙の穴が埋まったか」= coverage の改善が見えない**（常用語はもともと
UniDic+Sudachi で拾えているので blend しても ±0）。本命レバー（②モデル層＝Mozc 語彙ブレンド）の
効果を数値で追うには、**rare 語彙の被覆率を測る別の instrument** が要る。

前回（PR #226）の rare-300 は**その場でランダム抽出した使い捨て**で、committed asset として
残っていなかった → 再現できない。今回それを**決定的・再現可能なファイル**として固定する。

## 何を作ったか

- `model-pipeline/scripts/sample_coverage_set.py` — Mozc OSS 辞書 (`mozc-kanji-corpus.txt`,
  751,735 語, BSD-3-Clause) から **読みが一意に定まる rare 語**を固定 seed で決定的にサンプリング。
- `eval/coverage_mozc.tsv` — 上記で抽出した **300 件**（`seed=42`、`golden.tsv` と読み重複を除外）。
  形式は `golden.tsv` と同じ `<読み><TAB><期待表層>` なので `nuko eval --file` でそのまま読める。

**ラベル（期待表層）は Mozc 辞書の正規表記そのもの**（LLM が創作していない）。これは
「自動生成＋高頻度 human review を作らない」「推測で正解を決めない」（グローバル規約・#247 の教訓）
の両方を満たすための設計判断：サンプリングは決定的、ラベルは信頼できる辞書由来。

## 位置づけ: ranking gate ではなく coverage tracker

| セット | 役割 | 判定 |
|---|---|---|
| `eval/golden.tsv` (31) | 常用語の**順位**品質 | 回帰ゲート（**悪化ゼロ**を守る） |
| `eval/coverage_mozc.tsv` (300) | rare 語彙の**被覆** | before/after トラッカー（ゲートにしない） |

coverage は pre-blend で低く出るのが当然なので、Top-1 の絶対値で合否は付けない。
**レバーを入れた前後の Top-5 被覆率の差**を見る instrument。

## baseline 実測 (2026-12-08, `--release`, pre-blend 47MB 辞書)

いまインストール済みの `SKK-JISYO.akaza` は **47MB = Mozc ブレンド前**（blend 版は ~61MB）。
よって下記は「**ブレンド前（before）**」の数値：

| metric | ranking golden.tsv (31) | coverage_mozc.tsv (300) |
|---|---|---|
| Top-1 | 80.65% (25/31) | 58.00% (174/300) |
| Top-3 | 90.32% | 60.67% |
| Top-5 | 96.77% | 61.67% (185/300) |
| MRR | 0.873 | 0.595 |
| Purity@5 | 85.81% | 57.32% |

→ coverage の **Top-5 61.67%** = rare 語の約 38% は上位5にも出てこない（＝語彙の穴）。
miss は `大横田→大横た/おお横た`、`岩鶴→岩づる/岩津る` のように**辞書に単語が無く分割 or
かな/半角 fallback**になるもの＝正当な coverage gap（ラベル誤りではないと `--show-misses` で確認）。

## レバー③ 実測: Mozc 語彙ブレンド before/after (2026-12-08)

既存のブレンド済み辞書 `model-pipeline/work/dump/20261122-203422SKK-JISYO.mozc.akaza`
(60.8MB) を隔離した model dir (`NUKO_AKAZA_MODEL_DIR`、他5ファイルは symlink) に置いて実測。
**ユーザーのインストール済みモデルは一切触っていない**（計測のみ）。

| metric | BEFORE (pre-blend 47MB) | AFTER (blend 60.8MB) | 差 |
|---|---|---|---|
| coverage Top-1 | 58.00% | 95.00% | +37.0 |
| coverage Top-5 | 61.67% | **99.00%** | **+37.3** |
| coverage Purity@5 | 57.32% | 95.45% | +38.1 |
| ranking golden Top-1 | 80.65% | 80.65% | **±0（回帰なし）** |
| ranking golden Purity@5 | 85.81% | 87.10% | +1.3 |

→ **rare 語彙の被覆は劇的に改善**（Top-5 61.67%→99.00%）。常用語 ranking は回帰ゼロ。

### ⚠️ 正直な注意（この Top-1 +37 は過大評価しないこと）

この coverage セットは **Mozc 辞書の『読みが一意な』エントリから抽出**している。ブレンドは
その Mozc エントリを辞書へ足すので、**「セットの出所」と「レバーの出所」が同じ（循環）**。
読みが一意なので、辞書に入った瞬間 Top-1 を取る → **Top-1 95% は循環由来で、実ユーザーの
Top-1 改善をそのまま意味しない**。信頼できるのは **coverage(Top-5=到達可能)** の指標：
「打った rare 語が候補に出るか」が 62%→99% に上がった、が正しい読み方。前回スパイクの
独立 rare-300 では blend 後 Top-1 は 66.67% に留まった（同音異義の競合があるため）。

∴ **#230 コスト補間（blend 語を同音異義の中で Top-1 に押し上げる）が要るかは、この
unique-reading セットでは測れない**（多表層読みを除外しているため）。測るなら「同音異義を
含む別の coverage セット」か、スパイクの rare-300 方式が要る（follow-up）。

## 使い方 / 次手（レバー ③ の計器として）

```bash
cargo build --release --bin nuko --features akaza
# coverage (いまは before):
./target/release/nuko eval --libakaza --file eval/coverage_mozc.tsv --show-misses
# ランキング回帰ゲート:
./target/release/nuko eval --libakaza
```

**レバー ③ (Mozc 語彙ブレンドのコスト補間 #230) を試すとき**: `model-pipeline` で
`MOZC_BLEND=1` の辞書を再生成 → 配置 → 上記 coverage を再測し、**Top-5 被覆率の before/after**で
効果を数値化する（「潰した感」でなく「何%上がったか」）。前回スパイクでは rare-300 で
Top-5 46%→90% を観測（使い捨てセット）。本セットで再現性のある形で追える。

## 再生成（別 seed / 別件数が要るとき）

```bash
python3 model-pipeline/scripts/sample_coverage_set.py \
  --corpus model-pipeline/work/mozc-kanji-corpus.txt \
  --out eval/coverage_mozc.tsv --n 300 --seed 42 --exclude eval/golden.tsv
```

---

（ソース: 実測 2026-12-08 `nuko eval --libakaza`。抽出元 Mozc OSS 辞書 = google/mozc
BSD-3-Clause。ランキング Golden baseline は [[nuko-ime-accuracy-bench]] と一致。）
