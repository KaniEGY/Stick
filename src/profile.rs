use serde::{Deserialize, Serialize};

/// Hunter-style progress is purely cosmetic and never changes project files.
#[derive(Serialize, Deserialize, Clone)]
pub struct UserProfile {
    pub username: String,
    pub avatar_path: Option<String>,
    pub total_seconds_spent: u64,
    pub total_frames_drawn: u64,
    pub xp: u64,
    #[serde(default)]
    pub total_painted_layers: u64,
    #[serde(default)]
    pub cloud_account_id: Option<String>,
    #[serde(default)]
    pub sync_token: Option<String>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    pub(crate) discord: Option<crate::cloud_sync::discord::Identity>,
}

impl Default for UserProfile {
    fn default() -> Self {
        Self {
            username: "Shadow Artist".to_string(),
            avatar_path: None,
            total_seconds_spent: 0,
            total_frames_drawn: 0,
            total_painted_layers: 0,
            xp: 0,
            cloud_account_id: None,
            sync_token: None,
            discord: None,
        }
    }
}

/// Level 0 -> 1 requires 100 XP, 1 -> 2 requires 150 XP,
/// and each successive requirement grows by 15%, rounded up.
pub fn xp_required_for_level(level: u32) -> u64 {
    if level == 0 { return 100; }
    let mut xp = 150u64;
    for _ in 1..level {
        let next = (xp / 100).saturating_mul(115)
            .saturating_add(((xp % 100) * 115).div_ceil(100));
        if next <= xp { return u64::MAX; } // overflow guard
        xp = next;
    }
    xp.max(150)
}

/// The highest representable level is defined by the same curve as the progress bar.
pub(crate) fn max_artist_level() -> u32 {
    static MAX: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *MAX.get_or_init(|| UserProfile { xp:u64::MAX, ..Default::default() }.get_level_progress().0)
}

pub fn rank_for_level(level: u32) -> &'static str {
    match level {
        0..=5 => "F",
        6..=10 => "E",
        11..=15 => "D",
        16..=20 => "C",
        21..=25 => "B",
        26..=30 => "A",
        31..=35 => "A+",
        _ => "S",
    }
}

// 40 openings x 25 endings = 1,000 unique bilingual motivational lines.
// Every combination is generated locally; no extra sound/image downloads.
const EN_OPENINGS: [&str; 40] = [
    "Great work!", "You're on a roll!", "Another level cleared!",
    "Your skills are growing!", "What a comeback!", "Nice progress!",
    "Keep that momentum!", "Your next scene is waiting!", "You're improving!",
    "That's a clean move!", "Look at those frames!", "Your ideas matter!",
    "Your focus paid off!", "The next level is yours!", "A new milestone!",
    "That was sharp!", "You earned this!", "Progress unlocked!",
    "Your timing is getting better!", "You're building something great!",
    "Keep drawing!", "You nailed that!", "Your art is taking shape!",
    "Every detail counts!", "You're getting stronger!", "That's your style!",
    "Your storyboard is coming alive!", "Good instincts!",
    "The hard work shows!", "You're one step closer!",
    "Great timing!", "That takes skill!", "You've got creative energy!",
    "Your animation is leveling up!", "That's a strong finish!",
    "Keep exploring!", "Another win for your art!", "Your practice pays off!",
    "That deserves a celebration!", "New skills unlocked!"
];
const AR_OPENINGS: [&str; 40] = [
    "عاش يا فنان!", "إنت ماشي جامد!", "مستوى جديد يا بطل!",
    "مهارتك بتزيد!", "رجعة قوية!", "تقدم ممتاز!",
    "كمّل بنفس الحماس!", "المشهد الجاي مستنيك!", "مستواك بيتحسن!",
    "الحركة دي مظبوطة!", "بص على الفريمات دي!", "أفكارك ليها قيمة!",
    "تركيزك جاب نتيجة!", "المستوى الجاي ليك!", "إنجاز جديد!",
    "دي حركة شاطرة!", "إنت تستاهل!", "تقدم جديد اتفتح!",
    "توقيتك بقى أحسن!", "إنت بتعمل حاجة مميزة!",
    "كمّل رسم!", "ظبطتها صح!", "رسوماتك بدأت تظهر!",
    "كل تفصيلة بتفرق!", "إنت بتقوى!", "ده ستايلك!",
    "الأنيميشن بتاعك بيدب فيه الحياة!", "اختيار موفق!",
    "تعبك باين!", "قربت أكتر!",
    "توقيت ممتاز!", "شغل محتاج مهارة!", "إبداعك عالي!",
    "الأنيميشن بيتطور معاك!", "قفلة قوية!",
    "جرّب أفكار جديدة!", "إنجاز جديد لرسمك!", "تمرينك جاب نتيجة!",
    "تستاهل احتفال!", "مهارات جديدة اتفتحت!"
];
const EN_ENDINGS: [&str; 25] = [
    "Keep going!", "Stay creative!", "Try another idea!",
    "One frame at a time.", "You've got this!", "Make something new!",
    "Keep your own style.", "That effort counts.", "On to the next shot!",
    "Your best work is ahead.", "Enjoy the process.", "Practice makes progress.",
    "There's more to explore.", "Trust your eye.", "Keep experimenting.",
    "Take your time and create.", "The canvas is yours.", "Make every frame count.",
    "New skills take practice.", "Your creativity leads.", "Build your own world.",
    "Go for the next challenge.", "Make it move.", "Stay curious.",
    "Turn that idea into a scene."
];
const AR_ENDINGS: [&str; 25] = [
    "كمّل!", "خليك مبدع!", "جرّب فكرة جديدة!",
    "فريم ورا فريم.", "إنت قدها!", "اعمل حاجة جديدة!",
    "خليك على ستايلك.", "تعبك مش بيروح.", "يلا على اللقطة الجاية!",
    "أحلى شغل لسه جاي.", "استمتع بالرسم.", "التمرين بيجيب نتيجة.",
    "لسه فيه كتير تتعلمه.", "ثق في عينك.", "كمّل تجاربك.",
    "خد راحتك وابدع.", "اللوحة لوحتك.", "خلي كل فريم ليه قيمة.",
    "المهارة محتاجة تدريب.", "إبداعك هو الأساس.", "ابني عالمك بنفسك.",
    "شد حيلك في التحدي الجاي.", "خلّي الرسمة تتحرك.", "خليك فضولي.",
    "حوّل الفكرة لمشهد."
];

const AR_BONUS_LEVEL_UP_LINES: [&str; 100] = [
    "إيه الشغل الحلو ده؟ كده البرنامج نفسه اتبسط!",
    "مستوى جديد؟ طب استنى علينا شوية يا فنان!",
    "إنت بتجمع مستويات ولا بتجمع فريمات؟ عاش!",
    "الخط ده لو اتكلم هيقولك كمّل يا معلم.",
    "واضح إن الماوس دخل معاك مود البطولة.",
    "يا سلام! المستوى طلع قبلك يجري.",
    "كده الرسمة بدأت تقول أنا هنا اهو.",
    "مبروك! شوية كمان والكانفا تطلب أوتوجراف.",
    "النهارده مفيش فريم عايز يقف قدامك.",
    "إنت مش بترسم، إنت بتروّض البيكسلات.",
    "اللقطة دي خدت حقها وزيادة.",
    "شغل نضيف يخلي Ctrl+Z ياخد أجازة.",
    "برافو! حتى الكي فريم مبسوط منك.",
    "المستوى زاد، والكسل نقص. معادلة محترمة.",
    "إنت داخل على الفريمات بنية صافية وشغل تقيل.",
    "حبة تركيز كمان وهتخلّي التايم لاين يسقفلك.",
    "الستايل بتاعك بدأ يبقى له بصمة.",
    "الخطوط اتظبطت وقالت إحنا تمام كده.",
    "إيه يا عم السرعة دي؟ سيب مستوى لغيرك!",
    "فنان ورايق، وده أخطر كومبو.",
    "الرسمة قربت تبقى أحسن من الفكرة اللي في دماغك.",
    "كده الواحد يفتح المشروع وهو مطمن.",
    "أهو ده الشغل اللي يخلي الحفظ واجب وطني.",
    "كل فريم بتحطه بيقول للبعده شد حيلك.",
    "عاش! إنت عامل زحمة مواهب هنا.",
    "المستوى الجديد وصل وقال أنا حاجز مكاني.",
    "مفيش حاجة اسمها صدفة، ده تمرين باين.",
    "أهو كده القلم خد على إيدك.",
    "بصراحة؟ الفريم ده واخد وضعه أوي.",
    "كده الخط بقى ماشي على مزاجك مش العكس.",
    "إنت قربت تخلي الأخطاء تخاف تظهر.",
    "شغل موزون يخلي الـFPS يحترم نفسه.",
    "المشهد ده محتاج يتعلّق له شهادة تقدير.",
    "حلو! خلي الحماس شغال ومتقفلش المشروع.",
    "المستوى زاد من غير واسطة، كله شغل إيدك.",
    "إنت بتعمل تقدم يبان من أول نظرة.",
    "أهو ده الفرق بين أجرب وبين هظبطها.",
    "لو الكانفا ليها رأي كانت قالت عاش.",
    "الخطوة الصغيرة دي طلعت مستوى كامل.",
    "مبروك! عندك إذن رسمي تكمل جامد.",
    "واضح إنك داخل تعمل شغل مش جاي تتفرج.",
    "كل تعديل صح بيقربك من النسخة اللي في دماغك.",
    "كده التايم لاين بقى ملعبك.",
    "المستوى الجديد جه في معاده بالظبط.",
    "حركة حلوة، وفريم أحلى، وكمل على كده.",
    "إنت بتتعلم بسرعة تخلي الأدوات نفسها تقلق.",
    "الرسمة اتعدلت، والمود اتعدل معاها.",
    "شوية شوية؟ لأ، إنت ماشي حلو أهو.",
    "المستوى زاد، يعني مفيش حجة للكسل دلوقتي.",
    "خلي عينك على التفاصيل، هي دي اللي بتفرق.",
    "إنت ماسك الخط من إيده وبتوديه مكانه.",
    "أحلى حاجة إن التقدم باين مش محتاج شرح.",
    "كمّل قبل ما الحماس يطلب استراحة.",
    "كده الفريم اتربّى صح.",
    "مبروك! نقطة خبرة ورا نقطة لحد القمة.",
    "الشغل ده يقول إنك فاهم إنت عايز إيه.",
    "المشهد بيقولك متوقفش هنا.",
    "إنت عامل تفاهم محترم مع القلم النهارده.",
    "كده كل نقرة بقت ليها لازمة.",
    "مستوى جديد يعني تحدي جديد، يلا بينا.",
    "النتيجة دي تستاهل حفظ مرتين احتياطي.",
    "إنت بتخلي الصعب يبقى شوية سحب ونقط.",
    "الخطوط بقت سامعة الكلام، دي علامة كويسة.",
    "الحركة دي فيها شغل دماغ مش مجرد سحب.",
    "عاش! المشروع بدأ يبقى له شخصية.",
    "إنت بتزوّد المستوى والبرنامج بيزوّد احترامه.",
    "الفريم ده عدّى التفتيش بنجاح.",
    "واضح إنك اتفقت مع الإبداع من ورا ضهرنا.",
    "مبروك! الرتبة بتعلى والشغل بيشهد.",
    "التركيز ده لو اتباع كان غلي.",
    "حلو أوي، بس متنساش تحفظ قبل ما تتفلسف.",
    "إنت كده رسميًا عدو الفراغ الأبيض.",
    "الفكرة وصلت للكانفا من غير ما تضيع في السكة.",
    "كده كل حاجة جاية في مكانها.",
    "المستوى بيطلع وإنت لسه بتسخّن.",
    "لو فيه زر عاش كنت ضغطتهولك دلوقتي.",
    "إنت بتطلع من كل غلطة بحاجة أحسن.",
    "الفريم الجاي عليه ضغط بعد الشغل ده.",
    "برافو! كده الواحد يحب يكمل اللقطة.",
    "المشهد اتظبط لدرجة إنه عايز إعادة.",
    "حركة ورا حركة وإنت بتبني ستايلك.",
    "الفرق بين أول فريم ودلوقتي بيتكلم لوحده.",
    "مستوى جديد، نفس الفنان، بس أخطر.",
    "الخطوط دي باين عليها اتدربت كويس.",
    "إنت بتشتغل بهدوء والنتيجة عاملة دوشة.",
    "الكانفا فاضية؟ مش لفترة طويلة وإنت موجود.",
    "المستوى ده اتاخد بالشغل مش بالحظ.",
    "كمل، واضح إن عندك لقطة لسه مستخبية.",
    "إنت كده بتدي للفريم قيمة مش بس وقت.",
    "كل مرة بتظبط تفصيلة، المشروع كله بيكسب.",
    "النهارده القلم ملوش حجة معاك.",
    "مبروك! خلي عينك على اللي بعده.",
    "الشغل الحلو بيبان حتى قبل التصدير.",
    "إنت دخلت مرحلة مفيش فيها رجوع للقديم.",
    "الرسمة قالت خلاص، الشخص ده فاهمني.",
    "مستوى جديد اتحجز باسمك.",
    "أهو كده المجهود بقى له رقم على الشاشة.",
    "كمل بنفس النفس، الباقي هييجي.",
    "فريم مضبوط أحسن من عشرة مستعجلين.",
    "آخر مستوى؟ أكيد لأ. يلا على اللي بعده!"
];

pub fn level_up_message(variant: usize, is_arabic: bool) -> String {
    if let Some(&(ar,en)) = variant.checked_sub(1000).and_then(|i|crate::level_flash::LINES.get(i)){
        return if is_arabic {ar}else{en}.to_owned();
    }
    // Keep the original 40×25 base space one-to-one so all 1,000 variants
    // remain distinct. Bonus Egyptian lines enrich selected variants instead
    // of replacing the base sentence (which would introduce duplicates).
    let idx = variant.wrapping_mul(37) % 1000;
    let first = idx / 25;
    let second = idx % 25;
    if is_arabic {
        let base = format!("{} {}", AR_OPENINGS[first], AR_ENDINGS[second]);
        if variant.is_multiple_of(3) {
            format!("{} {}", base,
                AR_BONUS_LEVEL_UP_LINES[(variant / 3) % AR_BONUS_LEVEL_UP_LINES.len()])
        } else {
            base
        }
    } else {
        format!("{} {}", EN_OPENINGS[first], EN_ENDINGS[second])
    }
}

/// 0..99 variants select 10 distinct pitch bands x 10 melodic/rhythmic patterns.
pub fn level_up_sound_variant(level: u32, xp: u64, seed: u64) -> u8 {
    (seed.wrapping_add(xp).wrapping_add(level as u64 * 131) % 100) as u8
}

fn profile_paths() -> Vec<std::path::PathBuf> {
    let mut paths = Vec::new();
    if let Some(base) = std::env::var_os("LOCALAPPDATA") {
        paths.push(std::path::PathBuf::from(base).join("StickStudio").join("user_profile.json"));
    }
    if let Ok(exe) = std::env::current_exe() {
        paths.push(exe.with_file_name("user_profile.json"));
    }
    paths
}

impl UserProfile {
    pub fn load() -> Self {
        for path in profile_paths() {
            if let Ok(data) = std::fs::read_to_string(path) {
                if let Ok(parsed) = serde_json::from_str(&data) { return parsed; }
            }
        }
        Self::default()
    }

    pub fn save(&self) {
        let _ = self.try_save();
    }

    pub(crate) fn try_save(&self) -> bool {
        let Ok(json)=serde_json::to_vec_pretty(self) else {return false;};
        for path in profile_paths() {
            if Self::replace_profile(&path,&json).is_ok() {return true;}
            // A stale primary file would mask a successful fallback on restart.
            if path.exists() {return false;}
        }
        false
    }

    fn replace_profile(path:&std::path::Path,json:&[u8]) -> std::io::Result<()> {
        use std::io::Write;
        if let Some(parent)=path.parent(){std::fs::create_dir_all(parent)?;}
        let nonce=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default().as_nanos();
        let temp=path.with_extension(format!("{}.{}.tmp",std::process::id(),nonce));
        let mut file=std::fs::File::create_new(&temp)?;
        let result=file.write_all(json);
        drop(file);
        let result=result.and_then(|_|std::fs::rename(&temp,path));
        if result.is_err(){let _=std::fs::remove_file(&temp);}
        result
    }

    pub fn get_level_progress(&self) -> (u32, u64, u64) {
        let mut level: u32 = 0;
        let mut remaining = self.xp;
        loop {
            let required = xp_required_for_level(level);
            if remaining < required || level == u32::MAX {
                return (level, remaining, required);
            }
            remaining -= required;
            level += 1;
        }
    }

    // Preview only. Saving requires an explicit choice by the local artist.
    pub(crate) fn xp_at_level(&self, target:u32) -> Option<u64> {
        if target>max_artist_level() {return None;}
        let (_,within,required)=self.get_level_progress();
        let base=(0..target).try_fold(0u64, |sum,n| sum.checked_add(xp_required_for_level(n)))?;
        let offset=(u128::from(within)*u128::from(xp_required_for_level(target))/u128::from(required)) as u64;
        Some(base.saturating_add(offset))
    }

    pub fn get_hunter_rank(&self) -> &'static str {
        rank_for_level(self.get_level_progress().0)
    }

    pub fn add_xp_check_levelup(&mut self, amount: u64) -> bool {
        if amount == 0 { return false; }
        let old = self.get_level_progress().0;
        self.xp = self.xp.saturating_add(amount);
        let new = self.get_level_progress().0;
        self.save();
        new > old
    }

    pub fn format_playtime(&self, is_arabic: bool) -> String {
        let hours = self.total_seconds_spent / 3600;
        let minutes = (self.total_seconds_spent % 3600) / 60;
        if is_arabic {
            format!("{} ساعة و {} دقيقة", hours, minutes)
        } else {
            format!("{}h {}m", hours, minutes)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn egyptian_level_up_bonus_has_one_hundred_distinct_lines() {
        let unique: std::collections::HashSet<_> =
            AR_BONUS_LEVEL_UP_LINES.iter().copied().collect();
        assert_eq!(AR_BONUS_LEVEL_UP_LINES.len(),100);
        assert_eq!(unique.len(),100);
        for index in 0..100 {
            let msg=level_up_message(index*3,true);
            assert!(!msg.trim().is_empty());
        }
    }

    #[test]
    fn thresholds_match_requested_growth() {
        assert_eq!(xp_required_for_level(0), 100);
        assert_eq!(xp_required_for_level(1), 150);
        assert_eq!(xp_required_for_level(2), 173);
        assert_eq!(xp_required_for_level(3), 199);
        for i in 2..35 {
            assert!(xp_required_for_level(i) > xp_required_for_level(i - 1));
        }
    }

    #[test]
    fn ranks_match_every_requested_boundary() {
        for (level, rank) in [(0,"F"), (5,"F"), (6,"E"), (10,"E"), (11,"D"),
            (15,"D"), (16,"C"), (20,"C"), (21,"B"), (25,"B"), (26,"A"),
            (30,"A"), (31,"A+"), (35,"A+"), (36,"S"), (40,"S")] {
            assert_eq!(rank_for_level(level), rank, "level {level}");
        }
    }

    #[test]
    fn profile_replacement_retains_other_artist_fields() {
        let dir=std::env::temp_dir().join(format!("stick-level-save-{}",std::process::id()));
        let path=dir.join("artist.json");
        let mut p=UserProfile{username:"Artist".into(),xp:50,..Default::default()};
        UserProfile::replace_profile(&path,&serde_json::to_vec(&p).unwrap()).unwrap();
        p.xp=p.xp_at_level(9).unwrap();
        UserProfile::replace_profile(&path,&serde_json::to_vec(&p).unwrap()).unwrap();
        let saved:UserProfile=serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved.username,"Artist");
        assert_eq!(saved.get_level_progress().0,9);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(),1);
        let _=std::fs::remove_file(path);
        let _=std::fs::remove_dir(dir);
    }

    #[test]
    fn level_change_keeps_progress_and_bounds_without_mutating_the_profile() {
        let mut p=UserProfile{xp:50,..Default::default()};
        assert_eq!(p.xp_at_level(1),Some(175));
        assert_eq!(p.xp,50);
        p.xp=175;
        assert_eq!(p.xp_at_level(0),Some(50));
        assert_eq!(p.xp_at_level(u32::MAX),None);
        p.xp=p.xp_at_level(max_artist_level()).unwrap();
        assert_eq!(p.get_level_progress().0,max_artist_level());
    }

    #[test]
    fn starts_at_zero_and_needs_100_xp_for_first_level() {
        let mut profile = UserProfile::default();
        assert_eq!(profile.get_level_progress(), (0,0,100));
        profile.xp = 99;
        assert_eq!(profile.get_level_progress().0, 0);
        profile.xp = 100;
        assert_eq!(profile.get_level_progress(), (1,0,150));
        profile.xp = 250;
        assert_eq!(profile.get_level_progress(), (2,0,173));
    }

    #[test]
    fn exactly_one_thousand_distinct_messages_in_each_language() {
        use std::collections::HashSet;
        for arabic in [false, true] {
            let all: HashSet<_> = (0..1000).map(|i| level_up_message(i, arabic)).collect();
            assert_eq!(all.len(),1000);
        }
    }

    #[test]
    fn old_saved_profiles_migrate_without_dropping_xp() {
        let profile: UserProfile = serde_json::from_str(
            r#"{"username":"Artist","avatar_path":null,"total_seconds_spent":12,"total_frames_drawn":20,"xp":235}"#
        ).unwrap();
        assert_eq!(profile.xp,235);
        assert_eq!(profile.total_painted_layers,0);
    }

    #[test]
    fn sound_pool_has_one_hundred_variants() {
        let all: std::collections::HashSet<_> = (0..100).map(
            |i| level_up_sound_variant(0, i as u64, 0)
        ).collect();
        assert_eq!(all.len(),100);
    }
}
