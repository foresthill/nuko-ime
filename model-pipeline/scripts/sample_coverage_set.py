#!/usr/bin/env python3
"""Mozc OSS 辞書から再現可能な coverage 評価セットを抽出する。

ねらい (#231 / docs/ARCHITECTURE §3.4 の精度 KPI):
  常用語の ranking Golden (`eval/golden.tsv`) だけでは「語彙の穴が埋まったか」=
  coverage の改善が見えない (2026-11-22 Mozc blend 実測で判明。
  claudedocs/2026-11-22-mozc-vocab-blend-result.md 参照)。
  そこで **rare な固有名詞・熟語** の読み→表層ペアを辞書から決定的に抽出し、
  `nuko eval --libakaza --file <out>` で Top-1/Top-5/Purity@5 を測れる instrument にする。

なぜ辞書由来か (推測禁止・自動生成+human review を作らない、の両立):
  ラベル (期待表層) は **Mozc 辞書の正規表記そのもの** を使う。LLM が表層を創作して人間が
  後追いレビューする構図を避ける。サンプリングは固定 seed で決定的 = 再現可能。

出力形式: `eval/golden.tsv` と同じ `<読み(ひらがな)> <TAB> <期待表層>`。
  → 既存の `nuko eval --file` でそのまま読める。

使い方:
  python3 model-pipeline/scripts/sample_coverage_set.py \
      --corpus model-pipeline/work/mozc-kanji-corpus.txt \
      --out eval/coverage_mozc.tsv --n 300 --seed 42

ライセンス: 抽出元 Mozc OSS 辞書は BSD-3-Clause (google/mozc)。出力ヘッダに帰属を付す。
"""
from __future__ import annotations

import argparse
import random
import sys
import unicodedata

# ひらがな (濁点・半濁点・長音記号・ゐゑを含む) のみ許容する読みの範囲。
_HIRAGANA_OK = set("ぁあぃいぅうぇえぉおかがきぎくぐけげこごさざしじすずせぜそぞ"
                   "ただちぢっつづてでとどなにぬねのはばぱひびぴふぶぷへべぺほぼぽ"
                   "まみむめもゃやゅゆょよらりるれろゎわゐゑをんーゔ")


def is_hiragana_reading(yomi: str) -> bool:
    return len(yomi) > 0 and all(ch in _HIRAGANA_OK for ch in yomi)


def has_kanji(surface: str) -> bool:
    for ch in surface:
        name = unicodedata.name(ch, "")
        if name.startswith("CJK UNIFIED IDEOGRAPH"):
            return True
    return False


def load_entries(path: str) -> list[tuple[str, str]]:
    """`surface/yomi` 行を (yomi, surface) に変換して返す。コメント(;;)・空行は無視。"""
    out: list[tuple[str, str]] = []
    with open(path, encoding="utf-8") as f:
        for line in f:
            line = line.rstrip("\n")
            if not line or line.startswith(";;"):
                continue
            if "/" not in line:
                continue
            surface, _, yomi = line.partition("/")
            surface, yomi = surface.strip(), yomi.strip()
            if surface and yomi:
                out.append((yomi, surface))
    return out


def load_exclude_readings(path: str | None) -> set[str]:
    """ranking Golden と読みが被るものを除外して、coverage と ranking の役割を分ける。"""
    if not path:
        return set()
    readings: set[str] = set()
    with open(path, encoding="utf-8") as f:
        for line in f:
            line = line.strip()
            if not line or line.startswith("#"):
                continue
            yomi = line.split("\t", 1)[0].strip()
            if yomi:
                readings.add(yomi)
    return readings


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--corpus", required=True, help="mozc-kanji-corpus.txt (surface/yomi)")
    ap.add_argument("--out", required=True, help="出力 TSV (yomi<TAB>surface)")
    ap.add_argument("--n", type=int, default=300, help="抽出件数 (既定 300)")
    ap.add_argument("--seed", type=int, default=42, help="乱数 seed (再現性、既定 42)")
    ap.add_argument("--min-yomi", type=int, default=3, help="読みの最小文字数 (既定 3)")
    ap.add_argument("--max-yomi", type=int, default=12, help="読みの最大文字数 (既定 12)")
    ap.add_argument("--exclude", default=None,
                    help="読みを除外する TSV (例 eval/golden.tsv)。ranking と重複回避。")
    args = ap.parse_args()

    entries = load_entries(args.corpus)
    exclude = load_exclude_readings(args.exclude)

    # フィルタ: 読みはひらがなのみ・長さ範囲内・表層に漢字を含む・1 表層 1 読みが一意に定まるもの。
    # 読みが曖昧 (複数表層) なものは coverage ラベルを一意に決められないので落とす (推測しない)。
    by_reading: dict[str, set[str]] = {}
    for yomi, surface in entries:
        if yomi in exclude:
            continue
        if not (args.min_yomi <= len(yomi) <= args.max_yomi):
            continue
        if not is_hiragana_reading(yomi):
            continue
        if not has_kanji(surface):
            continue
        by_reading.setdefault(yomi, set()).add(surface)

    unique = sorted(y for y, surfs in by_reading.items() if len(surfs) == 1)
    if len(unique) < args.n:
        print(f"warning: 一意な読みが {len(unique)} 件しかなく n={args.n} に満たない",
              file=sys.stderr)

    rng = random.Random(args.seed)
    picked = sorted(rng.sample(unique, min(args.n, len(unique))))

    with open(args.out, "w", encoding="utf-8") as w:
        w.write("# nuko-ime 変換 coverage 評価セット (rare 語彙の被覆測定・回帰ゲートではない)\n")
        w.write("#\n")
        w.write("# 形式: <読み(ひらがな)> <TAB> <期待表層>。`eval/golden.tsv` と同形式。\n")
        w.write("#   `nuko eval --libakaza --file eval/coverage_mozc.tsv` で Top-1/Top-5/Purity@5 を測る。\n")
        w.write("#\n")
        w.write("# 目的: 常用語 ranking Golden では見えない『語彙の穴が埋まったか』(coverage) を測る instrument。\n")
        w.write("#   Mozc 語彙ブレンド (#226) 等の効果は Top-5 被覆率の before/after で追う。\n")
        w.write("#   ラベル (期待表層) は Mozc 辞書の正規表記そのもの (LLM 創作でない)。\n")
        w.write(f"#   抽出: sample_coverage_set.py --n {args.n} --seed {args.seed} "
                f"(決定的・再現可能)。読みが一意に定まる rare 語のみ。\n")
        w.write("#\n")
        w.write("# ライセンス: 抽出元 Mozc OSS 辞書は BSD-3-Clause (google/mozc)。\n")
        w.write("\n")
        for yomi in picked:
            surface = next(iter(by_reading[yomi]))
            w.write(f"{yomi}\t{surface}\n")

    print(f"wrote {len(picked)} entries to {args.out} (seed={args.seed})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
