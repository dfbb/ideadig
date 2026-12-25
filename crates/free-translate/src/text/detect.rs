use crate::types::LangCode;

const SIMPLIFIED_MARKERS: &str = "这为与专业术语音里说们国学实发经时开关问题译费试简测评价动会后从对过还进来见机构标准错误网络电脑软件显示选择确认记录处理应用系统数据库链编辑设置单页风险环境参考内容资源导入转换优化协议状态读写删增产买车门东马鱼鸟龙点响启复奖审宽寻将层属师帮广庆废张归当彻总战扩扫损换控播敌断无旧条极档检欢岁毁汉游灵灾热爱独献现画留监离种积稳竞类线练组织细终继续维缓联胜脚获节营补装规视览解触订让议讲许访证识诉词详该请课谁调谈负责质购贴赛跃跨输辨边达迁运违连递遗邻钱键锁闭闲队阶陆陈难项顺须预领频飞饭饰馆验默";
const TRADITIONAL_MARKERS: &str = "這為與專業術語音裡說們國學實發經時開關問題譯費試測評價動會後從對過還進來見機構標準錯誤網絡電腦軟件顯示選擇確認記錄處理應用系統數據庫鏈編輯設置單頁風險環境參考內容資源導入轉換優化協議狀態讀寫刪增產買車門東馬魚鳥龍點響啟復獎審寬尋將層屬師幫廣慶廢張歸當徹總戰擴掃損換控播敵斷無舊條極檔檢歡歲毀漢遊靈災熱愛獨獻現畫留監離種積穩競類線練組織細終繼續維緩聯勝腳獲節營補裝規視覽解觸訂讓議講許訪證識訴詞詳該請課誰調談負責質購貼賽躍跨輸辨邊達遷運違連遞遺鄰錢鍵鎖閉閒隊階陸陳難項順須預領頻飛飯飾館驗默";

fn is_han(c: char) -> bool {
    matches!(
        c as u32,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2CEAF
    )
}

fn is_kana(c: char) -> bool {
    matches!(c as u32, 0x3040..=0x309F | 0x30A0..=0x30FF | 0x31F0..=0x31FF)
}

fn is_hangul(c: char) -> bool {
    matches!(c as u32, 0xAC00..=0xD7AF | 0x1100..=0x11FF | 0x3130..=0x318F)
}

fn is_cyrillic(c: char) -> bool {
    matches!(c as u32, 0x0400..=0x052F)
}

fn is_greek(c: char) -> bool {
    matches!(c as u32, 0x0370..=0x03FF)
}

fn is_hebrew(c: char) -> bool {
    matches!(c as u32, 0x0590..=0x05FF)
}

fn is_arabic(c: char) -> bool {
    matches!(c as u32, 0x0600..=0x06FF | 0x0750..=0x077F)
}

fn is_devanagari(c: char) -> bool {
    matches!(c as u32, 0x0900..=0x097F)
}

fn is_thai(c: char) -> bool {
    matches!(c as u32, 0x0E00..=0x0E7F)
}

pub fn has_han_script(text: &str) -> bool {
    text.chars().any(is_han)
}

/// Returns `true` when text contains any non-Latin script (Han, Kana, Hangul, Cyrillic,
/// Greek, Hebrew, Arabic, Devanagari, Thai, etc.).
pub fn has_non_latin_han_script(text: &str) -> bool {
    text.chars().any(|c| {
        is_han(c)
            || is_kana(c)
            || is_hangul(c)
            || is_cyrillic(c)
            || is_greek(c)
            || is_hebrew(c)
            || is_arabic(c)
            || is_devanagari(c)
            || is_thai(c)
    })
}

/// Distinguishes Simplified (`ZhHans`) vs Traditional (`ZhHant`) Chinese using exclusive
/// high-frequency character evidence.
pub fn detect_chinese_script(text: &str) -> Option<LangCode> {
    let mut hans = 0usize;
    let mut hant = 0usize;
    for c in text.chars() {
        let in_hans = SIMPLIFIED_MARKERS.contains(c);
        let in_hant = TRADITIONAL_MARKERS.contains(c);
        if in_hans && !in_hant {
            hans += 1;
        } else if in_hant && !in_hans {
            hant += 1;
        }
    }
    if hant > hans && hant >= 1 {
        Some(LangCode::ZhHant)
    } else if hans > hant && hans >= 1 {
        Some(LangCode::ZhHans)
    } else {
        None
    }
}

fn stopword_score(words: &[&str], stops: &[&str]) -> usize {
    words.iter().filter(|w| stops.contains(w)).count()
}

/// Local high-confidence language detection returning `None` for short or ambiguous snippets.
pub fn detect_language_high_confidence(text: &str) -> Option<LangCode> {
    let mut han = 0usize;
    let mut kana = 0usize;
    let mut hangul = 0usize;
    let mut cyrillic = 0usize;
    let mut greek = 0usize;
    let mut hebrew = 0usize;
    let mut arabic = 0usize;
    let mut devanagari = 0usize;
    let mut thai = 0usize;
    let mut latin = 0usize;

    for c in text.chars() {
        if is_kana(c) {
            kana += 1;
        } else if is_hangul(c) {
            hangul += 1;
        } else if is_han(c) {
            han += 1;
        } else if is_cyrillic(c) {
            cyrillic += 1;
        } else if is_greek(c) {
            greek += 1;
        } else if is_hebrew(c) {
            hebrew += 1;
        } else if is_arabic(c) {
            arabic += 1;
        } else if is_devanagari(c) {
            devanagari += 1;
        } else if is_thai(c) {
            thai += 1;
        } else if c.is_alphabetic() {
            latin += 1;
        }
    }

    if kana >= 2 {
        return Some(LangCode::Ja);
    }
    if hangul >= 2 {
        return Some(LangCode::Ko);
    }
    if han >= 2 && han * 2 >= latin {
        return detect_chinese_script(text).or(Some(LangCode::ZhHans));
    }
    if cyrillic >= 4 {
        let is_uk = text
            .chars()
            .any(|c| matches!(c, 'ї' | 'Ї' | 'і' | 'І' | 'є' | 'Є' | 'ґ' | 'Ґ'));
        return Some(if is_uk { LangCode::Uk } else { LangCode::Ru });
    }
    if greek >= 4 {
        return Some(LangCode::Other(std::sync::Arc::from("el")));
    }
    if hebrew >= 4 {
        return Some(LangCode::Other(std::sync::Arc::from("he")));
    }
    if arabic >= 4 {
        return Some(LangCode::Ar);
    }
    if devanagari >= 4 {
        return Some(LangCode::Hi);
    }
    if thai >= 4 {
        return Some(LangCode::Th);
    }

    if latin < 12 {
        return None;
    }

    let lower = text.to_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphabetic() && c != '\'')
        .filter(|w| !w.is_empty())
        .collect();
    if words.len() < 3 {
        return None;
    }

    // Distinct Latin diacritics provide strong short-circuit hints.
    if lower.chars().any(|c| {
        matches!(
            c,
            'ă' | 'â' | 'đ' | 'ê' | 'ô' | 'ơ' | 'ư' | 'ắ' | 'ệ' | 'ộ' | 'ứ'
        )
    }) && stopword_score(&words, &["là", "và", "của", "không", "trong", "một", "này"]) >= 1
    {
        return Some(LangCode::Vi);
    }

    let candidates: &[(LangCode, &[&str])] = &[
        (
            LangCode::En,
            &[
                "the", "is", "are", "and", "of", "to", "in", "that", "for", "with", "this", "it",
                "from", "on", "as", "an", "be", "not", "was", "have",
            ],
        ),
        (
            LangCode::De,
            &[
                "der", "die", "das", "und", "ist", "ein", "eine", "nicht", "mit", "für", "auf",
                "den", "von", "zu", "dem", "sich", "auch", "wie", "einem", "einer",
            ],
        ),
        (
            LangCode::Fr,
            &[
                "le", "la", "les", "de", "des", "un", "une", "et", "est", "en", "pour", "dans",
                "que", "qui", "pas", "sur", "plus", "avec", "ce", "sont",
            ],
        ),
        (
            LangCode::Es,
            &[
                "el", "la", "los", "las", "de", "del", "en", "y", "es", "un", "una", "por", "para",
                "con", "que", "no", "se", "su", "como", "más",
            ],
        ),
        (
            LangCode::Pt,
            &[
                "o", "a", "os", "as", "de", "do", "da", "em", "e", "é", "um", "uma", "para", "com",
                "não", "que", "por", "se", "mais", "como",
            ],
        ),
        (
            LangCode::It,
            &[
                "il", "lo", "la", "gli", "le", "di", "del", "della", "e", "è", "un", "una", "per",
                "con", "che", "non", "sono", "come", "nel", "più",
            ],
        ),
        (
            LangCode::Nl,
            &[
                "de", "het", "een", "van", "en", "in", "is", "op", "te", "met", "voor", "dat",
                "niet", "zijn", "ook", "naar", "aan",
            ],
        ),
        (
            LangCode::Pl,
            &[
                "i", "w", "na", "z", "do", "nie", "się", "jest", "to", "że", "o", "jak", "dla",
                "od", "po",
            ],
        ),
        (
            LangCode::Cs,
            &[
                "a", "v", "se", "na", "je", "to", "že", "z", "do", "pro", "s", "k", "jako", "jsou",
                "ale",
            ],
        ),
        (
            LangCode::Tr,
            &[
                "ve", "bir", "bu", "için", "ile", "da", "de", "ne", "çok", "olarak", "gibi", "daha",
            ],
        ),
        (
            LangCode::Id,
            &[
                "yang", "dan", "di", "ke", "dari", "untuk", "ini", "itu", "dengan", "tidak",
                "adalah", "pada", "dalam",
            ],
        ),
    ];

    let mut best: Option<(LangCode, usize)> = None;
    let mut second = 0usize;
    for (lang, stops) in candidates {
        let score = stopword_score(&words, stops);
        match best {
            None => best = Some((lang.clone(), score)),
            Some((_, best_score)) if score > best_score => {
                second = best_score;
                best = Some((lang.clone(), score));
            }
            Some(_) if score > second => {
                second = score;
            }
            _ => {}
        }
    }

    match best {
        Some((lang, score)) if score >= 2 && score > second => Some(lang),
        _ => None,
    }
}
