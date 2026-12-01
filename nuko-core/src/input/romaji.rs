//! ローマ字→かな変換
//!
//! 変換テーブルは Google Mozc プロジェクト (BSD-3) の
//! `romanji-hiragana.tsv` を基盤として使用する (`super::mozc_table` 参照)。
//! Mozc の生のテーブルだけでは "kanna" → "かんな" のような
//! ケースが扱えないため、「n」周辺の特殊処理と促音の同子音重ね処理は
//! このファイルでカスタムロジックを保持する。

use crate::error::Result;
use crate::input::mozc_table::MOZC_TABLE;

/// ローマ字からかなへの変換器
#[derive(Debug, Clone, Default)]
pub struct RomajiConverter {
    /// 未確定のローマ字バッファ
    buffer: String,
    /// 直前の出力が "nn" ルール由来の "ん" だったか。
    /// flush 時に buffer="n" が残っていても、これが true なら
    /// 「nn 完結直後の余分な n」と判断して "ん" を再出力しない。
    last_was_nn_emit: bool,
}

impl RomajiConverter {
    /// 新しいコンバーターを作成
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 入力を追加してかな変換を試みる
    ///
    /// # 引数
    /// * `input` - 追加するローマ字文字
    ///
    /// # 戻り値
    /// 変換されたかな文字列（変換できない場合は空文字列）
    pub fn input(&mut self, c: char) -> String {
        let c_lower = c.to_ascii_lowercase();

        // 「nn」完結直後の余剰 n (buffer="n", flag=true) の特殊処理。
        // この状態は kanna 互換のため buffer に "n" を残しているが、
        // 次に来る文字によって解釈を変える必要がある:
        //
        //   - 母音   → buffer="n" 維持。"na" 等で「な」行を作る (kanna→かんな 互換)
        //   - n      → 新音節の n と解釈し buffer="n" 維持 (konnnichi 対応)
        //   - y      → **余剰 n を捨てる**。"nnyou"→んよう / "honnyaku"→ほんやく に
        //              する (2026-09 修正)。標準規約では「ん+や/ゆ/よ」は "nn" で
        //              入力する (引用=innyou, 金曜=kinnyou, 翻訳=honnyaku, 信用=shinnyou)。
        //              旧実装は y も n を維持していたため "nnyou"→んにょう になり、
        //              これら超頻出語が打てなかった (ユーザー報告)。にゃ/にょ (yōon) は
        //              単一 n ("nyou"→にょう) で従来どおり出せる。こんにゃく等の
        //              「ん+にゃ行」は "konnnyaku" (n 3 個) で入力する。
        //   - 上記以外 (子音) → 余剰 n を捨てて新音節として処理
        //
        // 子音ケースの例: "konnbannha" (こん+ばん+は) で nn→ん の後に b/h が来る。
        // ここで buffer="nb"/"nh" にして n+子音処理を走らせると、再度 "ん" が
        // 出力されて composition に "んん" が積まれ "こんんばんんは" となる。
        if self.buffer == "n" && self.last_was_nn_emit {
            self.last_was_nn_emit = false;
            if c_lower == 'n' {
                return String::new();
            }
            if !is_vowel(c_lower) {
                self.buffer.clear();
            }
        }

        self.buffer.push(c_lower);

        // 促音の処理（同じ子音が続く場合）
        // 例: "tt" → "っ" を出力し、バッファには "t" を残す
        if self.buffer.len() >= 2 {
            let chars: Vec<char> = self.buffer.chars().collect();
            let len = chars.len();
            if len >= 2
                && chars[len - 2] == chars[len - 1]
                && !is_vowel(chars[len - 1])
                && chars[len - 1] != 'n'
            {
                // バッファには子音1文字だけを残す（っを入れない）
                self.buffer = chars[len - 1].to_string();
                self.last_was_nn_emit = false;
                return "っ".to_string();
            }
        }

        // 最長一致でテーブルを検索
        if let Some(kana) = self.try_convert() {
            return kana;
        }

        String::new()
    }

    /// バッファの内容を変換を試みる
    fn try_convert(&mut self) -> Option<String> {
        // 「n」の特別処理
        if self.buffer == "n" {
            return None; // まだ確定しない
        }

        // 「n'」は特別処理（テーブルで直接マッチ）
        if self.buffer == "n'" {
            if let Some(entry) = MOZC_TABLE.get("n'") {
                self.buffer.clear();
                self.last_was_nn_emit = false;
                return Some(entry.kana.to_string());
            }
        }

        // テーブルから検索（最長一致）
        // 文字単位でスライスしてUTF-8境界問題を回避
        let chars: Vec<char> = self.buffer.chars().collect();

        // 「n」の後に子音が来た場合（母音とy以外）
        // 例: "nt" → "ん" + "t", "nn" → "ん" + "n"（kannaをかんなに変換するため）
        if chars.len() >= 2 && chars[0] == 'n' {
            let second = chars[1];
            if second != 'y' && !is_vowel(second) {
                self.buffer = chars[1..].iter().collect();
                // nn 由来の ん 出力 → buffer に残った "n" を flush で重複させない
                self.last_was_nn_emit = second == 'n';
                return Some("ん".to_string());
            }
        }

        // テーブルから検索（最長一致）
        // Mozc 3 列エントリ (例: "tch" → "っ" + next_state="ch") は
        // next_state を buffer に残して後続文字と結合させる。
        //
        // 注: buffer 先頭が 'n' で 2 文字以上ある場合は、Mozc TSV の "n → ん"
        // 単体エントリにフォールバックさせない。"ny" や "n+母音" は最長一致を
        // 待たないと "nyu" → "ん" + "ゆ" のような誤変換が起きる。
        let n_only_forbidden = chars.len() >= 2 && chars[0] == 'n';
        for len in (1..=chars.len()).rev() {
            if n_only_forbidden && len == 1 {
                continue;
            }
            let prefix: String = chars[..len].iter().collect();
            if let Some(entry) = MOZC_TABLE.get(prefix.as_str()) {
                let remaining: String = chars[len..].iter().collect();
                self.buffer = match entry.next_state {
                    Some(ns) => format!("{ns}{remaining}"),
                    None => remaining,
                };
                self.last_was_nn_emit = false;
                return Some(entry.kana.to_string());
            }
        }

        // バッファが長すぎる場合は先頭を破棄
        if chars.len() > 4 {
            self.buffer = chars[1..].iter().collect();
            return Some(chars[0].to_string());
        }

        None
    }

    /// バッファを強制的に確定する
    ///
    /// 入力終了時などに使用
    pub fn flush(&mut self) -> String {
        if self.buffer.is_empty() {
            self.last_was_nn_emit = false;
            return String::new();
        }

        // nn 完結直後の余分な「n」は重複出力しない
        // 例: "henn" → 'n','n' で「ん」を出した後 buffer="n" が残るが、
        //     これを flush でさらに「ん」化すると "へんん" になってしまう
        if self.buffer == "n" && self.last_was_nn_emit {
            self.buffer.clear();
            self.last_was_nn_emit = false;
            return String::new();
        }

        // 「n」単体は「ん」に変換
        if self.buffer == "n" {
            self.buffer.clear();
            self.last_was_nn_emit = false;
            return "ん".to_string();
        }

        // テーブルから変換を試みる
        if let Some(entry) = MOZC_TABLE.get(self.buffer.as_str()) {
            self.buffer.clear();
            self.last_was_nn_emit = false;
            return entry.kana.to_string();
        }

        // 変換できない場合はそのまま返す
        let result = self.buffer.clone();
        self.buffer.clear();
        self.last_was_nn_emit = false;
        result
    }

    /// バッファをクリアする
    pub fn clear(&mut self) {
        self.buffer.clear();
        self.last_was_nn_emit = false;
    }

    /// 現在のバッファ内容を取得
    #[must_use]
    pub fn buffer(&self) -> &str {
        &self.buffer
    }

    /// 文字列全体を一括変換
    pub fn convert(&mut self, input: &str) -> Result<String> {
        let mut result = String::new();

        for c in input.chars() {
            result.push_str(&self.input(c));
        }
        result.push_str(&self.flush());

        Ok(result)
    }
}

/// 母音かどうかを判定
fn is_vowel(c: char) -> bool {
    matches!(c, 'a' | 'i' | 'u' | 'e' | 'o')
}

/// 生ローマ字 `raw` のうち、変換後かな読みの char 範囲 `[kana_start, kana_end)` に
/// 対応する生ローマ字の部分文字列を返す（F9/F10 を文節単位に効かせる #250 用）。
///
/// [`RomajiConverter`] と同じ規則で 1 文字ずつ変換し、「生ローマ字を c 文字消費した時点で
/// 何文字のかなが確定したか」の対応表を作る。文節境界（かな char 位置）がこの対応表に
/// **ちょうど一致したときだけ** 生ローマ字を切り出す。一致しない場合
/// （1 入力が複数かなを同時に生む「きょ」の途中など、実際には文節境界が来ない位置）は
/// 推測を避けて `None` を返し、呼び出し側は従来の文全体変換へフォールバックする。
///
/// # 例
/// - `raw_for_kana_range("watashinonamae", 0, 3)` → `Some("watashi")`（わたし）
/// - `raw_for_kana_range("watashinonamae", 3, 4)` → `Some("no")`（の）
/// - 範囲が逆 / 境界不一致 → `None`
#[must_use]
pub fn raw_for_kana_range(raw: &str, kana_start: usize, kana_end: usize) -> Option<String> {
    if kana_end < kana_start {
        return None;
    }
    let raw_chars: Vec<char> = raw.chars().collect();
    let mut conv = RomajiConverter::new();
    let mut kana_len = 0usize;
    // kana_after[c] = 生ローマ字を c 文字消費した後のかな確定文字数。
    //   最後の 1 文字の後だけ flush を適用して末尾の "n"→"ん" を確定させる
    //   （文節変換は入力完了後なので buffer は flush 済みの状態に一致する）。
    let mut kana_after = Vec::with_capacity(raw_chars.len() + 1);
    kana_after.push(0usize); // c = 0（何も消費していない）
    for (i, &c) in raw_chars.iter().enumerate() {
        kana_len += conv.input(c).chars().count();
        if i + 1 == raw_chars.len() {
            kana_len += conv.flush().chars().count();
        }
        kana_after.push(kana_len);
    }
    // 境界 kana_start / kana_end にちょうど一致する最小の消費文字数を探す。
    // 一致が無い = 境界がかな単位の途中（きょ の き|ょ 等）→ 推測せず None。
    let start = kana_after.iter().position(|&k| k == kana_start)?;
    let end = kana_after.iter().position(|&k| k == kana_end)?;
    if end < start {
        return None;
    }
    Some(raw_chars[start..end].iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    /// テーブル駆動: 入力 → 期待出力 を一覧で検証。
    /// 境界値 (n 系・促音・外来音) はここに追記する。
    ///
    /// ## `nn` 規約と「ライブラリを使わない」判断 (2026-09-16 実測で確定)
    ///
    /// - `hanni` → **はんに** が本 IME の規約。「範囲(はんい)」は `han'i` で打つ。
    /// - これは Mozc 系 (本実装) と WanaKana (`wana_kana` crate) の **独立 2 実装が
    ///   一致** する挙動。`hanni→はんい` は ことえり固有の少数派挙動。
    /// - **ライブラリ (`wana_kana` 5.0) への置換は却下**。実測で `hanni` は同じ「はんに」
    ///   な上、`konnnichiha`→こんんにちは / `konnbannha`→こんんばんんは / `matcha`→まtちゃ
    ///   と、本実装が既に正しく処理しているケースを**回帰させる**。自前 n 処理の方が優秀。
    ///   詳細は memory `nuko-ime-romaji-library-eval` 参照。
    #[rstest]
    // 基本
    #[case("aiueo", "あいうえお")]
    #[case("kakikukeko", "かきくけこ")]
    // 「ん」系: ここが直近のバグ密集地帯
    #[case("kanna", "かんな")]
    #[case("konnichiha", "こんにちは")]
    #[case("konnnichiha", "こんにちは")] // 3 連続 n
    #[case("konnbannha", "こんばんは")] // nn → ん の後に子音 (n2+n2 パターン)
    #[case("konnban", "こんばん")] // nn → ん の後に b (子音)
    #[case("annki", "あんき")] // nn → ん の後に k (子音)
    #[case("annpan", "あんぱん")] // nn → ん の後に p (子音)
    #[case("dennsha", "でんしゃ")] // nn → ん の後に sh (子音クラスタ)
    #[case("nyu", "にゅ")] // ny で n 単体マッチに落ちないこと
    #[case("menyu", "めにゅ")]
    #[case("menyu-", "めにゅー")]
    #[case("nya", "にゃ")]
    #[case("nyo", "にょ")]
    #[case("shinya", "しにゃ")] // MS-IME 互換: ny は最長一致で にゃ。「真夜」は shin'ya
    #[case("shin'ya", "しんや")] // アポストロフィで「ん」を切り出す
    #[case("kan'i", "かんい")]
    #[case("han'i", "はんい")] // 「範囲」: アポストロフィ方式
    #[case("hanni", "はんに")] // kanna→かんな と同じ規則の帰結 (n1個で ん、残り ni→に)
    #[case("han'ei", "はんえい")] // 「繁栄」: アポストロフィ方式
    #[case("hannei", "はんねい")] // アポストロフィ無しは んね (nn→ん の後 ne)
    #[case("kojin'you", "こじんよう")] // 「個人用」: アポストロフィ方式
    #[case("kojinyou", "こじにょう")]
    // アポストロフィ無しは にょう (ny が最長一致)
    // ★ 「ん + や/ゆ/よ」= nn で入力する標準規約 (2026-09 修正、宝)。
    //    旧実装は nn+y を にゃ行にしていて超頻出語が打てなかった (ユーザー報告: 引用)。
    #[case("innyou", "いんよう")] // 引用
    #[case("innyoubun", "いんようぶん")] // 引用文 (元の報告ケース)
    #[case("kinnyoubi", "きんようび")] // 金曜日
    #[case("honnyaku", "ほんやく")] // 翻訳
    #[case("shinnyou", "しんよう")] // 信用
    #[case("shinnya", "しんや")] // 真夜 (アポストロフィ無しでも打てる)
    #[case("zennyu", "ぜんゆ")] // ん + ゆ
    #[case("konnnyaku", "こんにゃく")]
    // ん+にゃ は n 3 個 (nn→ん + nya→にゃ)
    // ★ 「ん系」統一ルールの対比 (宝、2026-09 ユーザー要望で全部固定):
    //    単一 n + y → にゃ行 (yōon) / n2個 + y → ん+や行 / n3個 + y → ん+にゃ行。
    //    母音は非対称で n2個 + 母音 → ん+な行 (kanna 互換)。
    #[case("nya", "にゃ")] // 1n+y = にゃ (yōon)
    #[case("shinya", "しにゃ")] // 1n+y = にゃ (真夜は shinnya)
    #[case("konnyaku", "こんやく")] // 2n+y = んや (こんにゃくは konnnyaku)
    #[case("zenya", "ぜにゃ")] // 1n+y = にゃ
    #[case("zennya", "ぜんや")] // 2n+y = んや (前夜)
    #[case("kannyou", "かんよう")] // 2n+y = んよう (慣用)
    #[case("onna", "おんな")] // 2n+母音 = んな (母音は再利用、非対称)
    #[case("hon'ya", "ほんや")]
    #[case("hen", "へん")]
    #[case("henn", "へん")]
    #[case("zannen", "ざんねん")]
    // ★ 多重 n (3個以上) の現状挙動を固定 (2026-10 ユーザー要望でロック)。
    //   現状: nn→ん を貪欲に畳むので、n3個+母音 は 2n と同じ ん+な行 になる。
    //   ユーザーの希望は将来 hannnei→はんえい (n 数で ん+母音 を打ち分け) だが、
    //   未実装。ここを変えるとこのテストが落ちて「仕様を変えた」と気づける。
    //   なお 反映(はんえい) は hannei のままでも変換層の nn_alternate で救済済み
    //   (engine.rs の nn_alternate_readings テスト参照)。はんえい直打ちは han'ei。
    #[case("nnn", "んん")] // n2個=ん + n1個=ん (母音が来ないので各々 ん)
    #[case("nnna", "んな")] // 3n+母音: nn→ん の後 na→な
    #[case("nnne", "んね")] // 同上 (ne→ね)
    #[case("hannnei", "はんねい")] // 3n+母音 = 2n と同じ (はんえい ではない、現状仕様)
    #[case("hannnnei", "はんんねい")] // 4n+母音: んん + ねい
    #[case("onnna", "おんな")] // 3n: 女 (んな 据え置き)
    #[case("annnai", "あんない")] // 3n: 案内 (んない 据え置き)
    // 促音
    #[case("kitte", "きって")]
    #[case("nippon", "にっぽん")]
    #[case("matcha", "まっちゃ")]
    #[case("jisshuu", "じっしゅう")]
    #[case("gakkou", "がっこう")]
    // 拗音
    #[case("kyouto", "きょうと")]
    #[case("shashin", "しゃしん")]
    // 外来音
    #[case("va", "ゔぁ")]
    #[case("vu", "ゔ")]
    #[case("fairu", "ふぁいる")]
    // 文章レベル
    #[case("watashihagakuseidesu", "わたしはがくせいです")]
    #[case("ohayougozaimasu", "おはようございます")]
    #[case("sumimasen", "すみません")]
    fn romaji_to_kana(#[case] input: &str, #[case] expected: &str) {
        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert(input).unwrap(), expected, "input: {input}");
    }

    #[test]
    fn test_basic_conversion() {
        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("aiueo").unwrap(), "あいうえお");
    }

    #[test]
    fn test_ka_gyou() {
        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("kakikukeko").unwrap(), "かきくけこ");
    }

    #[test]
    fn test_sokuon() {
        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("kitte").unwrap(), "きって");

        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("nippon").unwrap(), "にっぽん");
    }

    #[test]
    fn test_n_handling() {
        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("kanna").unwrap(), "かんな");

        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("kantan").unwrap(), "かんたん");
    }

    #[test]
    fn test_youon() {
        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("kyouto").unwrap(), "きょうと");

        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("shashin").unwrap(), "しゃしん");
    }

    #[test]
    fn test_nihongo() {
        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("nihongo").unwrap(), "にほんご");
    }

    #[test]
    fn test_dakuon() {
        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("gakkou").unwrap(), "がっこう");

        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("zannen").unwrap(), "ざんねん");

        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("denwa").unwrap(), "でんわ");

        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("tabemono").unwrap(), "たべもの");
    }

    #[test]
    fn test_handakuon() {
        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("panpan").unwrap(), "ぱんぱん");

        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("pinpon").unwrap(), "ぴんぽん");
    }

    #[test]
    fn test_small_kana() {
        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("xtu").unwrap(), "っ");

        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("ltu").unwrap(), "っ");

        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("xa").unwrap(), "ぁ");

        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("xya").unwrap(), "ゃ");
    }

    #[test]
    fn test_special_chars() {
        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("-").unwrap(), "ー");

        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert(".").unwrap(), "。");

        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert(",").unwrap(), "、");

        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("ra-men").unwrap(), "らーめん");
    }

    #[test]
    fn test_n_apostrophe() {
        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("kan'i").unwrap(), "かんい");

        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("shin'you").unwrap(), "しんよう");
    }

    #[test]
    fn test_uppercase_input() {
        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("NIHON").unwrap(), "にほん");

        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("ToKyO").unwrap(), "ときょ");
    }

    #[test]
    fn test_empty_input() {
        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("").unwrap(), "");
    }

    #[test]
    fn test_complex_words() {
        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("konnichiha").unwrap(), "こんにちは");

        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("arigatou").unwrap(), "ありがとう");

        let mut conv = RomajiConverter::new();
        assert_eq!(
            conv.convert("ohayougozaimasu").unwrap(),
            "おはようございます"
        );

        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("sumimasen").unwrap(), "すみません");
    }

    #[test]
    fn test_fa_row() {
        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("fairu").unwrap(), "ふぁいる");

        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("fea").unwrap(), "ふぇあ");
    }

    #[test]
    fn test_ji_zu_variations() {
        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("ji").unwrap(), "じ");

        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("zi").unwrap(), "じ");

        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("zu").unwrap(), "ず");

        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("du").unwrap(), "づ");
    }

    #[test]
    fn test_chi_tsu_variations() {
        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("chi").unwrap(), "ち");

        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("ti").unwrap(), "ち");

        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("tsu").unwrap(), "つ");

        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("tu").unwrap(), "つ");
    }

    #[test]
    fn test_shi_variations() {
        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("shi").unwrap(), "し");

        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("si").unwrap(), "し");

        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("shu").unwrap(), "しゅ");

        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("sya").unwrap(), "しゃ");
    }

    // ===== Mozc テーブル導入で広がったカバレッジ =====

    #[test]
    fn test_v_row_foreign_sounds() {
        // ゔ行 (外来音) は Mozc TSV に含まれる
        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("va").unwrap(), "ゔぁ");

        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("vu").unwrap(), "ゔ");
    }

    #[test]
    fn test_mozc_symbols() {
        // Mozc TSV の z プレフィックス記号
        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("z/").unwrap(), "・");

        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("z.").unwrap(), "…");

        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("z[").unwrap(), "『");
    }

    #[test]
    fn test_n_edge_cases() {
        // henn → へん (末尾の n が ん として描画されるべきだが、内部は buffer="n")
        // RomajiConverter 単体では buffer に "n" が残るため flush で "ん" になる
        let mut conv = RomajiConverter::new();
        let mut result = String::new();
        for c in "henn".chars() {
            result.push_str(&conv.input(c));
        }
        result.push_str(&conv.flush());
        assert_eq!(result, "へん", "henn → へん (flush で末尾 n を ん に)");
    }

    #[test]
    fn test_kanna_keeps_n_in_buffer() {
        // kanna → かんな
        // 1つ目の n は buffer、2つ目で ん 出力 + buffer に n、a で な
        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("kanna").unwrap(), "かんな");
    }

    #[test]
    fn test_hon_ya_apostrophe() {
        // 本屋 = ほんや
        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("hon'ya").unwrap(), "ほんや");
    }

    #[test]
    fn test_long_sokuon_chains() {
        // matcha = まっちゃ
        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("matcha").unwrap(), "まっちゃ");

        // jisshuu = じっしゅう
        let mut conv = RomajiConverter::new();
        assert_eq!(conv.convert("jisshuu").unwrap(), "じっしゅう");
    }

    #[test]
    fn test_consecutive_words() {
        // 文章レベルの連続入力
        let mut conv = RomajiConverter::new();
        assert_eq!(
            conv.convert("watashihagakuseidesu").unwrap(),
            "わたしはがくせいです"
        );
    }

    // ===== raw_for_kana_range: F9/F10 文節単位化 (#250) =====

    #[test]
    fn raw_for_kana_range_splits_by_bunsetsu() {
        // "watashinonamae" → わたし(0..3) / の(3..4) / なまえ(4..7)
        // 各文節のかな範囲から、打った生ローマ字をそのまま復元する。
        assert_eq!(
            raw_for_kana_range("watashinonamae", 0, 3).as_deref(),
            Some("watashi"),
            "わたし"
        );
        assert_eq!(
            raw_for_kana_range("watashinonamae", 3, 4).as_deref(),
            Some("no"),
            "の"
        );
        assert_eq!(
            raw_for_kana_range("watashinonamae", 4, 7).as_deref(),
            Some("namae"),
            "なまえ"
        );
    }

    #[test]
    fn raw_for_kana_range_preserves_shi_variants() {
        // 案B（reading からの逆変換）では推測になる「し = shi/si」を、
        // 生ローマ字をそのまま切り出すことで**打った通り**に復元する（#250 の肝）。
        assert_eq!(
            raw_for_kana_range("shiti", 0, 1).as_deref(),
            Some("shi"),
            "shi と打てば shi"
        );
        assert_eq!(
            raw_for_kana_range("siti", 0, 1).as_deref(),
            Some("si"),
            "si と打てば si"
        );
    }

    #[test]
    fn raw_for_kana_range_handles_sokuon_and_n() {
        // 促音・撥音をまたぐ範囲でも生ローマ字を取りこぼさない。
        // "nippon" → にっぽん (4 かな、全体)
        assert_eq!(
            RomajiConverter::new()
                .convert("nippon")
                .unwrap()
                .chars()
                .count(),
            4
        );
        assert_eq!(
            raw_for_kana_range("nippon", 0, 4).as_deref(),
            Some("nippon")
        );
        // "konnban" → こんばん (4 かな): nn→ん の後に子音 b を挟む境界でも全体復元。
        assert_eq!(
            raw_for_kana_range("konnban", 0, 4).as_deref(),
            Some("konnban")
        );
    }

    #[test]
    fn raw_for_kana_range_whole_reading() {
        // 全範囲 [0, total) は生ローマ字全体を返す。
        assert_eq!(
            raw_for_kana_range("howaito", 0, 4).as_deref(),
            Some("howaito"),
            "ほわいと 全体"
        );
    }

    #[test]
    fn raw_for_kana_range_returns_none_on_bad_range() {
        // 逆範囲 → None
        assert_eq!(raw_for_kana_range("watashi", 3, 1), None);
        // かな単位の途中で切る境界（きょ の き|ょ = kana index 1）→ 推測せず None
        //   "kyouto" → きょうと。き と ょ の間 (index 1) は生ローマ字の境界に無い。
        assert_eq!(
            raw_for_kana_range("kyouto", 1, 2),
            None,
            "きょ の途中は None"
        );
        // 範囲外（total 超え）→ None
        assert_eq!(raw_for_kana_range("abc", 0, 99), None);
    }
}
