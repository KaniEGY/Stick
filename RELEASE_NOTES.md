# Stick 4.8.1

**Stick من صنع هادي** · **Created by Hady** · [ابلكاش انميشن على يوتيوب](https://www.youtube.com/@%D8%A7%D8%A8%D9%84%D9%83%D8%A7%D8%B4-%D8%A7%D9%86%D9%85%D9%8A%D8%B4%D9%86)

## العربية (المصري)

### إيه الجديد؟

- من الرئيسية اختار «تحديث البرنامج» على أجهزة الغرفة عشان الكل يستفيد من الإصلاحات. صيغة المشروع ٩ واتصال الغرف ١٢ زي الإصدار السابق.
- وأنت بترسم اضغط Esc أو Ctrl+Z قبل ما ترفع إيدك عشان تلغي الخط أو الشكل من غير ما تخسر سجل الإعادة. Ctrl+S بيثبّت خط الفرشة ويحفظ المشروع.
- من «الأعضاء والصوت» شغّل المايك عشان تشوف مستوى صوتك. شغّل السماعة عشان تظبط صوت الغرفة عندك من غير ما تغيّر الصوت عند حد تاني.

### المشاكل اللي اتصلحت

- الخطوط الطويلة بتكمل بعد حد النقاط مع الاحتفاظ بأهم الانحناءات وتغيّرات الضغط. الرسم بين مفتاحين بيبدأ من الوضع اللي شايفه على الكانفا.
- إضافة خط والتراجع عنه على فريم موجود في الغرفة بقوا محتاجين نسخ بيانات أقل. المعاينة بتتبع اللير لو ترتيبه اتغيّر، وتقليل مدة لير زميلك مش بيحرّك القلم أثناء الرسم.
- لو البحث عن الغرف رجع ناقص وفاضي، القائمة بتحتفظ بآخر نتيجة لحد ٣٠ ثانية. اتصلحت مشكلة رجوع الصورة الشخصية بعد حذفها، وبقى البرنامج بيتجاهل أحداث الجلسة القديمة بعد نقل الاستضافة.
- البرنامج بيراجع محتوى المشروع بعد ضغطه وقبل استبدال النسخة القديمة. التصدير بيرفض اسم الملف لو امتداده غلط أو مستخدم في المشروع، وبيراجع طلب الإلغاء بعد كتابة البيانات على القرص.

## English (US)

### What's new

- Use Check for updates on all room devices to get the fixes. Project schema 9 and room protocol 12 are unchanged.
- Press Esc or Ctrl+Z before releasing the pen to discard a stroke or shape and keep your redo history. Ctrl+S commits a freehand stroke before saving.
- Open People & voice. Turn on the mic to see the input meter, or enable listening to adjust your own playback volume for this session.

### Bugs fixed

- Long strokes keep drawing at the point limit while retaining prominent turns and pressure changes. Drawing between keyframes starts from the visible interpolated pose.
- Adding and undoing strokes on an existing room keyframe copies less data. Live strokes follow reordered layers. Shortening a remote track keeps an active pen in place.
- An incomplete empty room scan retains previous results for up to 30 seconds. A pending import can no longer restore a removed portrait. Stale events after host handoff are discarded.
- Stick checks the compressed project against the original before replacing a save. Exports reject incompatible extensions and imported source paths, and check cancellation again after flushing to disk.
