use crate::persistence::sniff::sniff_project_bytes;
use crate::project::{AniProject, PROJECT_SCHEMA_VERSION};
use serde::Serialize;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Serialize)]
struct EnvelopeWrite<'a> {
    magic: &'static str,
    schema_version: u32,
    project: &'a AniProject,
}

#[derive(Debug, Clone)]
pub struct RecoveryEntry {
    pub path: PathBuf,
    pub file_name: String,
    pub timestamp_secs: u64,
    pub size_bytes: u64,
}

pub fn get_recovery_dir() -> PathBuf {
    if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
        return PathBuf::from(local_app).join("Stick").join("Recovery");
    }
    std::env::temp_dir().join("Stick_Recovery")
}

pub fn serialize_and_compress_project(project: &AniProject) -> Result<Vec<u8>, String> {
    super::validate_project_bounds(project)?;

    // Current projects can be streamed straight from their immutable snapshot.
    let mut migrated;
    let clean_proj = if project.schema_version == PROJECT_SCHEMA_VERSION {
        project
    } else {
        migrated = project.clone();
        migrated.schema_version = PROJECT_SCHEMA_VERSION;
        &migrated
    };

    let env = EnvelopeWrite {
        magic: "STICK_STUDIO_PROJECT",
        schema_version: PROJECT_SCHEMA_VERSION,
        project: clean_proj,
    };

    // Buffer the serializer's small writes. Only the compressed output and
    // the read-back pass need storage, not two parallel raw JSON documents.
    let encoder = zstd::stream::write::Encoder::new(Vec::new(), 3)
        .map_err(|e| format!("تعذر بدء ضغط المشروع: {e}"))?;
    let mut writer = BufWriter::with_capacity(64 * 1024, encoder);
    serde_json::to_writer(&mut writer, &env)
        .map_err(|e| format!("تعذر كتابة بيانات المشروع: {e}"))?;
    let compressed = writer.into_inner().map_err(|e| e.to_string())?
        .finish().map_err(|e| format!("فشل ضغط ملف المشروع: {e}"))?;

    // A well-formed JSON envelope is insufficient. In particular a NaN gets
    // encoded as null, which would leave the artist with an unreadable file.
    let (restored, _) = sniff_project_bytes(&compressed)
        .and_then(super::migration::decode_and_migrate)
        .map_err(|e| format!("فشل التحقق الداخلي من سلامة البيانات قبل الحفظ: {e}"))?;
    if restored != *clean_proj {
        return Err("تعذر استرجاع كل بيانات المشروع. ملفك الأصلي لم يتغير.".into());
    }

    Ok(compressed)
}

/// الحفظ الذري الآمن (Atomic Save):
/// 1. يكتب إلى ملف مؤقت .tmp في نفس مجلد الهدف
/// 2. يفرغ البيانات فعلياً إلى القرص (flush + sync_all)
/// 3. يتحقق من سلامة الملف المؤقت بقراءته وفحصه
/// 4. ينشئ نسخة احتياطية .bak من الملف القديم إن وجد
/// 5. يستبدل الملف الأصلي بأمان دون تدميره عند حدوث خطأ
pub fn save_project_atomic(project: &AniProject, target_path: &Path) -> Result<(), String> {
    let compressed = serialize_and_compress_project(project)?;

    let parent = target_path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .map_err(|e| format!("تعذر الوصول إلى مجلد الحفظ '{}': {}", parent.display(), e))?;

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let file_stem = target_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("project.stick");
    let tmp_path = parent.join(format!(".{}.{}.{}.tmp", file_stem, std::process::id(), nonce));

    // كتابة إلى الملف المؤقت مع sync_all
    {
        let mut tmp_file = File::options().write(true).create_new(true).open(&tmp_path)
            .map_err(|e| format!("فشل إنشاء الملف المؤقت للحفظ (تحقق من المساحة والصلاحيات): {}", e))?;
        if let Err(e) = tmp_file.write_all(&compressed) {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("انقطعت الكتابة أثناء الحفظ (تم الحفاظ على ملفك الأصلي سليماً): {}", e));
        }
        if let Err(e) = tmp_file.flush() {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("فشل تفريغ البيانات إلى القرص: {}", e));
        }
        if let Err(e) = tmp_file.sync_all() {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("فشل مزامنة الملف المؤقت مع القرص: {}", e));
        }
    }

    // قراءة الملف المؤقت من القرص للتحقق من عدم تلفه أثناء الكتابة
    let written_bytes = fs::read(&tmp_path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        format!("فشل التحقق من الملف المؤقت بعد كتابته: {}", e)
    })?;
    if written_bytes != compressed {
        let _ = fs::remove_file(&tmp_path);
        return Err("تم إلغاء الاستبدال: الملف المؤقت المكتوب على القرص غير مكتمل.".to_string());
    }

    // إذا كان الملف الأصلي موجوداً، أنشئ نسخة احتياطية .bak قبل الاستبدال
    let mut bak_name = target_path.as_os_str().to_owned();
    bak_name.push(".bak");
    let bak_path = PathBuf::from(bak_name);
    if target_path.exists() {
        // لا نتابع الاستبدال إن فشل النسخ الاحتياطي: الكتابة لا تستحق المخاطرة
        // بضياع النسخة الموجودة لدى المستخدم.
        // If copying fails, the previous backup must still be usable.
        let pending = tmp_path.with_extension("backup.tmp");
        let backup = (|| -> std::io::Result<()> {
            let mut source = File::open(target_path)?;
            let mut file = File::create_new(&pending)?;
            std::io::copy(&mut source,&mut file)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&pending,&bak_path)
        })();
        if let Err(e) = backup {
            let _ = fs::remove_file(&pending);
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("تم إلغاء الحفظ لأن إنشاء النسخة الاحتياطية فشل: {}", e));
        }
    }

    // الاستبدال الآمن المتوافق مع Windows
    if let Err(rename_err) = fs::rename(&tmp_path, target_path) {
        if target_path.exists() {
            let swap_old = parent.join(format!(".{}.{}.{}.old", file_stem, std::process::id(), nonce));
            if fs::rename(target_path, &swap_old).is_ok() {
                match fs::rename(&tmp_path, target_path) {
                    Ok(_) => {
                        let _ = fs::remove_file(&swap_old);
                        return Ok(());
                    }
                    Err(e2) => {
                        // استرجاع الملف الأصلي فوراً في حال فشل التبديل
                        let restored = fs::rename(&swap_old, target_path);
                        let _ = fs::remove_file(&tmp_path);
                        return match restored {
                            Ok(()) => Err(format!("فشل استبدال الملف الأصلي (تمت استعادة النسخة الأصلية): {e2}")),
                            Err(restore_err) => Err(format!("فشل الاستبدال والاستعادة: {e2}; {restore_err}. النسخة الأصلية محفوظة في {} والاحتياطية في {}.", swap_old.display(), bak_path.display())),
                        };
                    }
                }
            }
        }
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("تعذر حفظ الملف (ربما الملف مفتوح في برنامج آخر): {}", rename_err));
    }

    Ok(())
}

/// إنشاء نسخة احتياطية صريحة قبل ترقية ملف قديم حتى لا يُمس الأصل أبداً
pub fn create_legacy_backup_copy(original_path: &Path) -> Result<PathBuf, String> {
    let parent = original_path.parent().unwrap_or_else(|| Path::new("."));
    let stem = original_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("project");
    let ext = original_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("stick");
    // The same legacy filename may have been reused for another document.
    let bytes = fs::read(original_path).map_err(|e|e.to_string())?;
    for index in 0..1000 {
        let suffix=if index==0 {String::new()} else {format!("-{index}")};
        let backup = parent.join(format!("{stem}.legacy-backup{suffix}.{ext}"));
        match File::create_new(&backup) {
            Ok(mut out) => {
                if let Err(e)=out.write_all(&bytes).and_then(|_|out.sync_all()){
                    drop(out);
                    let _=fs::remove_file(&backup);
                    return Err(e.to_string());
                }
                return Ok(backup);
            }
            Err(e) if e.kind()==std::io::ErrorKind::AlreadyExists => {
                if fs::symlink_metadata(&backup).is_ok_and(|m|m.is_file() && m.len()==bytes.len() as u64)
                    && fs::read(&backup).is_ok_and(|b| b==bytes) {return Ok(backup);}
            }
            Err(e)=>return Err(e.to_string()),
        }
    }
    Err("No free legacy backup name".into())
}

const PREFIX: &str = "stick-auto-v2-";

fn managed_label(stem:&str)->Option<&str>{
    let (id,label)=stem.strip_prefix(PREFIX)?.split_once('-')?;
    (id.len()==32 && id.bytes().all(|x|x.is_ascii_hexdigit()) && !label.is_empty()).then_some(label)
}

pub fn write_recovery_snapshot(project: &AniProject, label: &str) -> Result<PathBuf, String> {
    snapshot_in(&get_recovery_dir(),project,label)
}

fn snapshot_in(dir:&Path,project:&AniProject,label:&str)->Result<PathBuf,String> {
    let label:String=label.chars().map(|c|if c.is_alphanumeric()||c=='-' {c}else{'_'}).take(32).collect();
    let label=if label.is_empty() {"project"}else{label.as_str()};
    let mut nonce=[0u8;16];
    getrandom::getrandom(&mut nonce).map_err(|e|e.to_string())?;
    let path=dir.join(format!("{PREFIX}{:032x}-{label}.stick",u128::from_le_bytes(nonce)));
    save_project_atomic(project,&path)?;
    expire_in(dir,SystemTime::now());
    Ok(path)
}

const RETENTION:std::time::Duration=std::time::Duration::from_secs(10*3600);
fn expire_in(dir:&Path,now:SystemTime) {
    let Ok(files)=fs::read_dir(dir) else{return};
    for item in files.flatten(){
        let path=item.path();
        if path.extension().and_then(|e|e.to_str())!=Some("stick"){continue;}
        let Some(stem)=path.file_stem().and_then(|s|s.to_str()) else{continue};
        let legacy=stem.strip_prefix("autosave_").and_then(|s|s.rsplit_once('_'))
            .is_some_and(|(label,id)|!label.is_empty() && id.len()==10 && id.bytes().all(|b|b.is_ascii_digit()));
        if !legacy && managed_label(stem).is_none(){continue;}
        let Ok(meta)=fs::symlink_metadata(&path) else{continue};
        if meta.is_file() && meta.modified().ok().and_then(|time|now.duration_since(time).ok())
            .is_some_and(|age|age>=RETENTION){
            let _=fs::remove_file(path);
        }
    }
}
pub fn cleanup_recovery(){expire_in(&get_recovery_dir(),SystemTime::now());}
pub fn list_recovery_snapshots()->Vec<RecoveryEntry> {cleanup_recovery();snapshots_in(&get_recovery_dir())}
fn snapshots_in(dir:&Path)->Vec<RecoveryEntry>{
    let mut entries:Vec<(SystemTime,RecoveryEntry)>=vec![];
    let Ok(files)=fs::read_dir(dir) else {return vec![];};
    for entry in files.flatten() {
        let path=entry.path();
        if path.extension().and_then(|e|e.to_str())!=Some("stick") {continue;}
        let Some(stem)=path.file_stem().and_then(|s|s.to_str()) else {continue};
        let Some(label)=managed_label(stem).or_else(||stem.strip_prefix("autosave_")) else {continue};
        let Ok(meta)=entry.metadata() else {continue};
        if !meta.is_file(){continue;}
        let time=meta.modified().unwrap_or(UNIX_EPOCH);
        entries.push((time,RecoveryEntry{
            file_name:label.to_owned(),path,
            timestamp_secs:time.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs(),
            size_bytes:meta.len(),
        }));
    }
    entries.sort_by_key(|(time,_)|std::cmp::Reverse(*time));
    entries.into_iter().map(|(_,e)|e).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn temp(name:&str)->PathBuf{
        let dir=std::env::temp_dir().join(format!("stick-{}-{}-{}",name,std::process::id(),SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn invalid_edit_cannot_replace_a_good_project_or_backup() {
        let dir = temp("readback");
        let target = dir.join("drawing.stick");
        let mut p = AniProject::default();
        save_project_atomic(&p, &target).unwrap();
        let before = fs::read(&target).unwrap();
        p.layers[0].opacity = f32::NAN;
        assert!(save_project_atomic(&p, &target).is_err());
        assert_eq!(fs::read(&target).unwrap(), before);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        assert_eq!(crate::persistence::open_project_safe(&target).unwrap().project, AniProject::default());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn fast_snapshots_are_distinct_and_only_managed_files_expire(){
        let dir=temp("retention");
        let manual=dir.join("رسم.stick");
        let legacy=dir.join("autosave_art_1682340000.stick");
        fs::write(&manual,b"manual").unwrap();
        fs::write(&legacy,b"legacy").unwrap();
        let mut seen=std::collections::HashSet::new();
        let mut p=AniProject::default();
        for i in 0..14 {
            p.layers[0].name=format!("frame {i}");
            let file=snapshot_in(&dir,&p,"تجربة").unwrap();
            assert!(file.exists());
            assert!(seen.insert(file));
        }
        assert_eq!(snapshots_in(&dir).len(),15);
        let latest=seen.iter().map(|file|fs::metadata(file).unwrap().modified().unwrap()).max().unwrap();
        expire_in(&dir,latest+RETENTION-std::time::Duration::from_secs(60));
        assert_eq!(snapshots_in(&dir).len(),15);
        assert_eq!(fs::read(&manual).unwrap(),b"manual");
        assert_eq!(fs::read(legacy).unwrap(),b"legacy");
        assert_eq!(fs::read_dir(&dir).unwrap().count(),16);
        expire_in(&dir,latest+RETENTION);
        assert!(snapshots_in(&dir).is_empty());
        assert_eq!(fs::read(&manual).unwrap(),b"manual");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sibling_extensions_and_changed_legacy_originals_keep_distinct_backups(){
        let dir=temp("backups");
        for ext in ["stick","ah2d"] {
            let path=dir.join(format!("art.{ext}"));
            fs::write(&path,ext).unwrap();
            save_project_atomic(&AniProject::default(),&path).unwrap();
        }
        for ext in ["stick","ah2d"] {
            assert_eq!(fs::read_to_string(dir.join(format!("art.{ext}.bak"))).unwrap(),ext);
        }
        let path=dir.join("archive.stick");
        fs::write(&path,"first").unwrap();
        let first=create_legacy_backup_copy(&path).unwrap();
        assert_eq!(create_legacy_backup_copy(&path).unwrap(),first);
        fs::write(&path,"second").unwrap();
        let second=create_legacy_backup_copy(&path).unwrap();
        assert_ne!(first,second);
        assert_eq!(fs::read(first).unwrap(),b"first");
        assert_eq!(fs::read(second).unwrap(),b"second");
        fs::remove_dir_all(dir).unwrap();
    }
}
