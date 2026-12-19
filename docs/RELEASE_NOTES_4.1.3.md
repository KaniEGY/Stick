# Stick 4.1.3 — Raster paint bucket

## العربية (المصري)

### إيه الجديد؟
- افتح دلو التلوين واختار «راستر». «مساحة متصلة» بتلوّن المنطقة اللي ضغطت عليها. «كل المساحات المشابهة» بتلوّن نفس اللون في أماكن منفصلة بضغطة واحدة.
- زوّد «تفاوت اللون» عشان تشمل درجات قريبة، أو خلّيه صفر عشان تختار اللون المطابق بس. البكسلات الشفافة بالكامل بتفضل منفصلة عن الألوان الظاهرة.
- كبّر أو صغّر منطقة التعبئة لحد 12 بكسل. خلّي القيمة صفر لتفعيل تنعيم حواف اللون. التمدد الزائد ممكن يغطّي خطوط رفيعة.
- تقدر ترجع لإعدادات الراستر الافتراضية بزر واحد. لو عندك تحديد بكسلات، البرنامج بيعرض أدوات الراستر اللي بتشتغل جوّه التحديد.
- احفظ مشروعك واضغط «تحديث البرنامج» من شاشة البداية أو مساحة العمل.

### المشاكل اللي اتصلحت
- التعبئة المتصلة مبقتش تخرج من التحديد وترجع تلوّن جزء منفصل منه. الضغط برّه التحديد بيسيب الرسمة زي ما هي.
- لو اخترت ليرات المرجع ومفيش مرجع ظاهر، هتظهر رسالة بدل ما الدلو يلوّن الخلفية كلها.
- الدلو بيقرأ الليرات المطلوبة من غير نسخ المشروع بالكامل. التلوين بيستخدم مساحة الجزء المحدد، وبيحافظ على موضعه والفراغات الشفافة.

## English (US)

### What's new
- Choose Paint Bucket → Raster. Use Connected for one area or All matches to recolor separate regions in one click.
- Adjust color tolerance to include nearby shades. Zero requires an exact match. Fully transparent pixels stay separate from visible colors.
- Shrink or grow by up to 12 pixels. Set the margin to zero to enable edge smoothing. Growth can cover narrow outlines.
- Reset raster controls in one click. Pixel selections now show the applicable raster controls.
- Save your work and select Check for updates on the home screen or in the editor.

### Bugs fixed
- Connected fill respects selection boundaries during traversal. Clicks outside the selection leave artwork unchanged.
- Reference-only fill warns when no visible reference layer is available.
- Raster sampling avoids copying the full project. Paint buffers are cropped to the selection bounds with offsets and holes preserved.

[Stick 4.1.2](https://github.com/KaniEGY/Stick/blob/main/docs/RELEASE_NOTES_4.1.2.md)
