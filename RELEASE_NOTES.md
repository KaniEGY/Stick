# Stick 6.4.1

**Stick من صنع هادي** · **Created by Hady** · [ابلكاش انميشن على يوتيوب](https://www.youtube.com/@%D8%A7%D8%A8%D9%84%D9%83%D8%A7%D8%B4-%D8%A7%D9%86%D9%85%D9%8A%D8%B4%D9%86)

## العربية (المصري)

### إيه الجديد؟

- التحديث ده للاستقرار والأداء. احفظ شغلك واختار «تحديث البرنامج» من الرئيسية. يُفضّل تحديث أجهزة الغرفة مع بعض.
- لو الواجهة وقفت ٣ ثواني أثناء المعالجة، Stick بيسجّل آخر مرحلة بطيئة محليًا في ملف last-slow-ui.txt من غير الرسمة أو بيانات الأعضاء.

### المشاكل اللي اتصلحت

- في الرسومات المزدحمة، الحبر بيحدّث الجزء اللي اتغيّر تحت القلم وبيحتفظ بمعاينة الخط الطويل.
- حسّنّا التعامل مع إغلاق مسار الحركة وصور المراجع وتبديل صورة الفنان أثناء العرض.
- قلّلنا تراكم حركات المؤشر ومعاينات القلم في الغرف. الصوت المتأخر بيتخطّى، والغرفة بتفضل ظاهرة لفترة أطول لو البحث اتأخر.
- لو استبدال الملف فشل، المشروع الأصلي بيفضل في مكانه. قلّلنا استهلاك الذاكرة في التحقق من الحفظ والتصدير، وحسّنّا استجابة الإلغاء.

## English (US)

### What's new

- This update focuses on stability and performance. Save your work and choose Check for updates on the home screen. Update room members together when possible.
- When an active UI pass stalls for three seconds, Stick records its last stage locally in last-slow-ui.txt without artwork or member details.

### Bugs fixed

- Dense pages now reuse the live ink preview and upload only the changed region as you draw.
- Improved image lifetime when closing motion previews and reference boards or replacing an artist portrait.
- Room queues discard superseded cursor and pen previews and skip stale audio. A slow directory refresh is less likely to hide an active room.
- A failed save replacement leaves the original project in place. Save verification and export use less temporary memory, and export checks for cancellation more often.
