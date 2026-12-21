# Stick 4.7.3

**Stick من صنع هادي** · **Created by Hady** · [ابلكاش انميشن على يوتيوب](https://www.youtube.com/@%D8%A7%D8%A8%D9%84%D9%83%D8%A7%D8%B4-%D8%A7%D9%86%D9%85%D9%8A%D8%B4%D9%86)

## العربية (المصري)

### إيه الجديد؟

- قبل ما تدخلوا الغرفة، احفظوا شغلكم واستخدموا «تحديث البرنامج» على كل الأجهزة وافتحوا غرفة جديدة. الإصدار ده بيستخدم بروتوكول ١١.
- صوت الغرفة بيستخدم Opus. شغّل المايك والسماعة من «الأعضاء والصوت». استخدم سماعة رأس لتقليل الصدى. صوت الشبكة المحلية المباشرة غير مشفّر.
- بعد التحديث فعّل النجمة من جديد. جوّه الغرفة افتح «الأعضاء والصوت» واختار «طلب صلاحيات الأدمن». بعد موافقة المضيف تقدر تكتم الصوت وتتحكم في الرسم وترتيب الليرات وتطرد أو تحظر أعضاء من الغرفة. المضيف يقدر يعيّن مشرف مباشرة أو يسحب الصلاحيات.
- تصدير WebP بيستخدم libwebp من غير فقد في الجودة. ملفات MP4 وMOV بتحط بيانات التشغيل في أول الملف عشان الفيديو يبدأ أثناء التحميل.

### المشاكل اللي اتصلحت

- تغيير الصورة الشخصية أو حذفها بيحدّث الصورة الصغيرة عند الموجودين. اختيار صورة الغرفة وتجهيز الصور بيتم في الخلفية.
- «مغادرة الغرفة» بيرجّعك للرئيسية وبيوقف المايك والسماعة. تسليم الاستضافة بيتم في الخلفية وبيفضل شغلك مفتوح محليًا.
- عالجنا تغيّر نبرة الصوت والتقطيع عند اختلاف تردد الأجهزة أو وصول كذا جزء من الصوت في نفس الوقت.
- الممحاة الجزئية أدق في قص الخطوط الطويلة عند طرف الممحاة وبتحافظ على ضغط القلم عند القص.
- الخطوط الطويلة بتحتفظ بنهايتها وتغيّرات الضغط. التصدير بيتجنب إعادة رسم الفريمات لمجرد وجود حركة في لير شفافيته صفر.

## English (US)

### What's new

- Save your work, use Check for updates on every device and start a new room. This release uses protocol 11.
- People & voice now uses Opus. Microphone and speakers are opt-in. Wear headphones to reduce echo. Direct LAN audio is unencrypted.
- Reactivate the star after updating, then choose People & voice → Request room admin access. The host can approve a visitor, appoint a moderator directly or revoke access. Moderators can mute, control drawing and layer order, remove members and block them from the room.
- WebP export now uses native lossless libwebp. MP4 and MOV exports put playback metadata at the start for progressive viewing.

### Bugs fixed

- The room receives small updates for profile photo changes and removals. Picking and preparing room and artist images runs in the background.
- Leave room returns to Home, stops local audio and transfers hosting in the background. The local project stays open.
- A continuous audio stream and a short playback buffer address pitch changes and gaps across device rates and network bursts.
- The partial eraser cuts long strokes accurately near its edge and preserves pen pressure at the cut.
- Long brush paths retain the end of the stroke and pressure changes. Invisible animation on fully transparent layers no longer forces extra frame renders.
