# Stick 4.9.0

**Stick من صنع هادي** · **Created by Hady** · [ابلكاش انميشن على يوتيوب](https://www.youtube.com/@%D8%A7%D8%A8%D9%84%D9%83%D8%A7%D8%B4-%D8%A7%D9%86%D9%85%D9%8A%D8%B4%D9%86)

## العربية (المصري)

### إيه الجديد؟

- من القائمة اختار «المشروع» ثم «النسخ والاسترجاع». سمّي نسخة قبل تعديل كبير واضغط «حفظ نسخة». تقدر تبحث عنها بالاسم. النسخ دي مؤقتة لمدة ١٠ ساعات، فاحفظ المشروع نفسه بـ Ctrl+S.
- لاسترجاع لير من نسخة قديمة، افتح مشروع أوفلاين واختار «الليرات» جنب النسخة واضغط «إضافة». اللير بيرجع فوق باقي الليرات وتقدر تتراجع بـ Ctrl+Z.
- من «الأعضاء والصوت» شوف زمن الاتصال بالمضيف بالملّي ثانية. مع تشغيل السماعة، اسم المتحدث بيظهر جنبه «بيتكلم». استخدم «تحديث البرنامج» على أجهزة الغرفة عشان تشوف مؤشرات الاتصال.

### المشاكل اللي اتصلحت

- الحفظ التلقائي بيتخطّى النسخ المتطابقة طالما النسخة السابقة سليمة وحديثة. النسخ اليدوية بتتحفظ حتى لو الرسم ما اتغيّرش.
- مراجعة تطابق المشاريع بقت في الخلفية عند المضيف عشان فحص الغرفة ما يعطّلش استقبال الخطوط والصوت. طلبات الفحص المتزامنة بتشترك في قراءة واحدة.
- استرجاع اللير بيحافظ على الفريمات والعلامات والرموز، حتى لو فيه رمز أحدث بنفس الاسم. صيغة الملفات واتصال الغرف متوافقين مع 4.8.

## English (US)

### What's new

- Open Project → Versions & recovery. Name a version before a major change and select Save version. Search by name. These copies expire after 10 hours, so keep using Ctrl+S for permanent saves.
- In an offline project, select Layers next to a version and choose Add. This restores a separate layer above the artwork. Ctrl+Z undoes the import.
- People & voice shows round-trip time to the host. With speakers enabled, speaking indicators respond to decoded audio. Use Check for updates on all room computers to enable latency readings.

### Bugs fixed

- Automatic recovery skips duplicate snapshots while a recent copy is still present and unchanged. Manual versions are always saved.
- Hosts process periodic consistency checks in the background. Concurrent requests share a document scan, keeping the connection reader available for ink and audio.
- Layer recovery keeps animation timing, markers and referenced symbols without replacing newer definitions. Project schema 9 and room protocol 12 remain compatible with 4.8.
