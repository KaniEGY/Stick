//! A short, click-through level reveal. Idle frames require no repaint.
use crate::{fix_ar, tr, AppLang};
use egui::{vec2, Align2, Color32 as C, FontId, Rect, Stroke};
pub const LINES: [(&str, &str); 50] = [
    (
        "إيدك خدت على الخط، كمّل!",
        "Your hand knows the line now. Keep going!",
    ),
    (
        "شخبطة امبارح بقت رسمة النهارده.",
        "Yesterday’s doodle is today’s drawing.",
    ),
    (
        "فريم ورا فريم، الحكاية بتتحرك.",
        "Frame by frame, your story moves.",
    ),
    (
        "الورقة الفاضية خلاص بقت صاحبتك.",
        "The blank page is on your side now.",
    ),
    (
        "بص على أول رسمة وشوف وصلت لفين.",
        "Look back at your first drawing. See the difference?",
    ),
    ("الحركة دي فيها روح!", "That movement has a pulse!"),
    (
        "كل محاولة علّمت إيدك حاجة.",
        "Every attempt taught your hand something.",
    ),
    (
        "جرّب زاوية جديدة، إيدك جاهزة.",
        "Try a new angle. You’re ready.",
    ),
    (
        "الخط اللي كان صعب بقى طالع لوحده.",
        "That tricky line feels natural now.",
    ),
    ("حتى الاسكتش السريع بيفرق.", "Even a quick sketch counts."),
    (
        "عينك بتلقط تفاصيل أكتر.",
        "Your eye catches more detail now.",
    ),
    (
        "لقطة كمان والمشهد يكمل.",
        "One more shot brings the scene together.",
    ),
    (
        "صبرك على التفاصيل باين.",
        "Your patience shows in the details.",
    ),
    ("اللون ده كان مستنيك.", "That color was waiting for you."),
    (
        "أهو تعبك بدأ يبان في الخط.",
        "Your practice shows in every line.",
    ),
    (
        "استراحة صغيرة وارجع بعين جديدة.",
        "Take a short break and come back with fresh eyes.",
    ),
    (
        "إنت اللي بتدي الشخصيات حياة.",
        "You bring your characters to life.",
    ),
    (
        "كمّل حتى لو الخط اعوجّ شوية.",
        "Keep going through the wobbly lines.",
    ),
    (
        "اللي بيرسم كل يوم بيفاجئ نفسه.",
        "Draw every day and surprise yourself.",
    ),
    (
        "كل رسمة ليها حكاية، احكي بتاعتك.",
        "Every drawing has a story. Tell yours.",
    ),
    (
        "في كل فريم حتة من خيالك.",
        "Each frame holds a piece of your imagination.",
    ),
    (
        "جرّب لون عمرك ما استخدمته.",
        "Try a color you’ve never used.",
    ),
    ("الخطوط البسيطة بتقول كتير.", "Simple lines can say a lot."),
    (
        "رسمتك بقى ليها طابعك.",
        "Your drawing has your signature now.",
    ),
    (
        "النهارده إيدك أجرأ من امبارح.",
        "Your strokes are bolder today.",
    ),
    (
        "كل مرة بترجع ترسم بتكسب.",
        "Every time you return to drawing, you win.",
    ),
    (
        "سيب مساحة للمفاجآت في الاسكتش.",
        "Leave room for surprises in your sketch.",
    ),
    (
        "خط صغير فتح باب لفكرة كبيرة.",
        "One little line sparked a big idea.",
    ),
    (
        "اللقطة الصعبة بتبدأ برسمتين.",
        "A tricky shot starts with two poses.",
    ),
    (
        "خد وقتك في الوقفة المهمة.",
        "Give that key pose time to land.",
    ),
    (
        "عينك اتدرّبت وإيدك لحقتها.",
        "Your hand is catching up with your eye.",
    ),
    (
        "جرّب ترسم نفس المشهد من فوق.",
        "Try drawing the scene from above.",
    ),
    ("تظبيط التوقيت لوحده فن.", "Timing is an art of its own."),
    (
        "شوف الفرق اللي عمله فريم واحد.",
        "Look how much one frame can change.",
    ),
    (
        "كفاية إنك بدأت، دلوقتي كمّل.",
        "You made the first mark. Keep going.",
    ),
    (
        "سيب القلم يجرب فكرة مجنونة.",
        "Let your pen try a wild idea.",
    ),
    (
        "نقطة نور صغيرة غيّرت المشهد.",
        "A tiny highlight changed the scene.",
    ),
    (
        "أحلى حاجة إنك لسه بتجرّب.",
        "The best part is that you’re still experimenting.",
    ),
    (
        "اسكتش النهارده ممكن يبقى بطل بكرة.",
        "Today’s sketch could be tomorrow’s hero.",
    ),
    (
        "كل خط ليه إيقاع، اسمع إيقاعك.",
        "Every line has a rhythm. Find yours.",
    ),
    (
        "فكرة كانت في دماغك بقت قدامك.",
        "An idea in your head is now on the page.",
    ),
    (
        "اتفرّج على المشهد تاني واستمتع بيه.",
        "Play the scene again and enjoy it.",
    ),
    (
        "جرّب تعبير جديد على وش الشخصية.",
        "Try a new expression on your character.",
    ),
    (
        "رسمة صغيرة كل يوم تعمل فرق كبير.",
        "A little drawing every day adds up.",
    ),
    (
        "إدي لنفسك فرصة تغلط وتتعلم.",
        "Give yourself room to make mistakes and learn.",
    ),
    (
        "الفرشة في إيدك، اختار المغامرة.",
        "Brush in hand, pick your adventure.",
    ),
    (
        "لسه عندك حكايات كتير تترسم.",
        "You have plenty more stories to draw.",
    ),
    (
        "برافو عليك، خلّصت خطوة كانت صعبة.",
        "You just cleared a tough step. Well done!",
    ),
    (
        "خد لحظة وافتخر باللي رسمته.",
        "Take a moment to be proud of your work.",
    ),
    (
        "المستوى الجديد ده بإيدك إنت.",
        "You drew your way to this level.",
    ),
];
pub fn show(ctx: &egui::Context, lang: AppLang, remaining: f64, level: u32, rank: &str, msg: &str) {
    let age = (4. - remaining) as f32;
    let ease = |x: f32| 1. - (1. - x.clamp(0., 1.)).powi(3);
    let enter = ease(age / 0.38);
    let opacity = enter * ease(remaining as f32 / 0.44);
    let screen = ctx.screen_rect();
    let w = (screen.width() - 32.).clamp(176., 432.);
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Tooltip,
        "level-flash".into(),
    ));
    let body = painter.layout(fix_ar(msg), FontId::proportional(15.), C::WHITE, w - 44.);
    let h = body.size().y + 104.;
    let top = screen.center_top() + vec2(0., 56. - 24. * (1. - enter));
    let rect = Rect::from_center_size(top + vec2(0., h * 0.5), vec2(w, h));
    let p = painter.with_clip_rect(Rect::from_center_size(
        rect.center(),
        vec2((w + 28.) * enter, h + 28.),
    ));
    let cyan = C::from_rgb(90, 224, 250);
    let gold = C::from_rgb(255, 205, 96);
    for (pad, a) in [(9., 0.035), (5., 0.07), (2., 0.15)] {
        p.rect_filled(rect.expand(pad), 6., cyan.gamma_multiply(a * opacity));
    }
    p.rect_filled(rect, 5., C::from_rgb(12, 22, 41).gamma_multiply(opacity));
    p.rect_stroke(
        rect.shrink(4.),
        3.,
        Stroke::new(1_f32, cyan.gamma_multiply(opacity * 0.54)),
    );
    for dx in [-1., 1.] {
        for dy in [-1., 1.] {
            let c = rect.center() + vec2(dx * w * 0.5, dy * h * 0.5);
            p.add(egui::Shape::line(
                vec![c - vec2(dx * 26., 0.), c, c - vec2(0., dy * 13.)],
                Stroke::new(2_f32, cyan.gamma_multiply(opacity)),
            ));
        }
    }
    p.text(
        top + vec2(0., 22.),
        Align2::CENTER_CENTER,
        tr(lang, "LEVEL UP", "مستوى جديد"),
        FontId::proportional(16.),
        cyan.gamma_multiply(opacity),
    );
    p.text(
        top + vec2(0., 55.),
        Align2::CENTER_CENTER,
        format!("LV. {level}   /   {rank}"),
        FontId::proportional(26. + 6. * (1. - enter)),
        gold.gamma_multiply(opacity),
    );
    let mut faded = p.clone();
    faded.set_opacity(opacity * ease((age - 0.12) / 0.24));
    faded.galley(top + vec2(-body.size().x * 0.5, 80.), body, C::WHITE);
    let progress = (remaining as f32 / 4.).clamp(0., 1.);
    p.rect_filled(
        Rect::from_min_size(
            rect.left_bottom() + vec2(9., -7.),
            vec2((w - 18.) * progress, 2.),
        ),
        1.,
        gold.gamma_multiply(opacity),
    );
    ctx.request_repaint_after(Duration::from_millis(if age < 0.42 || remaining < 0.5 {
        16
    } else {
        65
    }));
}
use std::time::Duration;
#[test]
fn fifty_distinct_pairs() {
    for ar in [true, false] {
        let set = (1000..1050)
            .map(|n| crate::profile::level_up_message(n, ar))
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(set.len(), 50);
    }
}
