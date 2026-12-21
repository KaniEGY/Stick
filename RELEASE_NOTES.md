# Stick 4.8.0

**Stick من صنع هادي** · **Created by Hady** · [ابلكاش انميشن على يوتيوب](https://www.youtube.com/@%D8%A7%D8%A8%D9%84%D9%83%D8%A7%D8%B4-%D8%A7%D9%86%D9%85%D9%8A%D8%B4%D9%86)

## العربية (المصري)

### إيه الجديد؟

- احفظ نسخة من مشاريعك القديمة قبل التحديث. Stick بيفتح المشاريع السابقة، والحفظ الجديد بيستخدم صيغة ٩. في الأونلاين استخدموا «تحديث البرنامج» على كل الأجهزة وافتحوا غرفة جديدة ببروتوكول ١٢.
- في مكتبة الفرش جرّب «شعيرات جافة» من التلوين و«نسيج الكتان» من الخامات. قوة الضغط بتغيّر كثافة اللون.
- افتح «إعدادات القلم» وجرّب الضغط على الكانفا. Windows Ink بيشتغل تلقائيًا. تقدر تختار WinTab لو تعريف التابلت بيدعمه أو egui للرجوع لطريقة الإدخال السابقة.
- من «مثبت اليد وشكل الفرشة والديناميكية» تقدر تشغّل أو توقف تسريع فرش الخامات بكارت الشاشة.
- في التايم لاين اضغط على أول فريم وبعدها Shift مع الضغط على آخر فريم لتحديد نطاق في نفس اللير. استخدم Home وEnd للبداية والنهاية، وAlt مع السهم اليمين أو الشمال للتنقل بين علامات اللير.

### المشاكل اللي اتصلحت

- التايم لاين بيتخطّى الليرات البعيدة عن الشاشة وقت التصفح مع الحفاظ على أماكن الفريمات وترتيب الليرات. اختيار مجموعات كبيرة بقى أقل تكلفة.
- الخطوط ذات الخامات بتعيد استخدام بيانات الطبعات عند التحريك والتكبير وتغيير اللون. مسار العرض السابق متاح للأجهزة غير المتوافقة.
- النسخ القديمة من الغرف بتظهر بتنبيه للتحديث قبل الدخول عشان اختلاف دعم الفرش ما يقطعش الاتصال وقت الرسم.

## English (US)

### What's new

- Keep a separate copy of older projects. Stick opens previous files and saves in schema 9. Use Check for updates on every computer and reopen the room together on protocol 12.
- Try Bristle in Painting and Linen in Texture. Pen pressure controls ink density.
- Open Pen settings for a live pressure meter. Windows Ink is automatic. Select WinTab for supported tablet drivers or egui for the previous input path.
- The brush library includes a GPU textured brushes switch under Stabilizer, tip & dynamics.
- Shift-click the second endpoint to select a range on one layer. Home and End jump to the timeline boundaries. Alt with the left or right arrow visits the previous or next annotation on that layer.

### Bugs fixed

- Large timelines skip offscreen tracks while browsing and use faster selection lookups. Media track ranges take a single pass per layer.
- Textured strokes can reuse cached GPU geometry across zoom, rotation and tint changes. Unsupported targets retain the existing renderer.
- Older rooms show an update notice before joining to avoid disconnects when new brush strokes arrive.
