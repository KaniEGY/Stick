//! Copy-on-write at both the layer and cel boundaries. Snapshots keep their
//! own ordered timeline, but only a cel that is actually edited needs new ink.
//! Serializers still see the original map from frame number to FrameData.
use crate::project::FrameData;
use serde::{Deserialize, Serialize};
use std::collections::{btree_map, BTreeMap};
use std::ops::{Index, RangeBounds};
use std::sync::Arc;

type Map = BTreeMap<usize, Arc<FrameData>>;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Keyframes(Arc<Map>);

impl PartialEq for Keyframes {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
            || (self.len() == other.len()
                && self
                    .0
                    .iter()
                    .zip(other.0.iter())
                    .all(|((i, a), (j, b))| i == j && (Arc::ptr_eq(a, b) || a == b)))
    }
}

fn borrow_cel<'a>((i, data): (&'a usize, &'a Arc<FrameData>)) -> (&'a usize, &'a FrameData) {
    (i, data)
}

type Iter<'a> = std::iter::Map<
    btree_map::Iter<'a, usize, Arc<FrameData>>,
    fn((&'a usize, &'a Arc<FrameData>)) -> (&'a usize, &'a FrameData),
>;

impl Keyframes {
    pub fn by_number(&self) -> &Map {
        &self.0
    }
    pub fn iter(&self) -> Iter<'_> {
        self.0.iter().map(borrow_cel)
    }
    pub fn keys(&self) -> btree_map::Keys<'_, usize, Arc<FrameData>> {
        self.0.keys()
    }
    pub fn range(
        &self,
        bounds: impl RangeBounds<usize>,
    ) -> impl DoubleEndedIterator<Item = (&usize, &FrameData)> {
        self.0.range(bounds).map(borrow_cel)
    }
    pub fn values(&self) -> impl DoubleEndedIterator<Item = &FrameData> {
        self.0.values().map(Arc::as_ref)
    }
    pub fn values_mut(&mut self) -> impl DoubleEndedIterator<Item = &mut FrameData> {
        Arc::make_mut(&mut self.0).values_mut().map(Arc::make_mut)
    }
    pub fn get(&self, key: &usize) -> Option<&FrameData> {
        self.0.get(key).map(Arc::as_ref)
    }
    pub fn get_mut(&mut self, key: &usize) -> Option<&mut FrameData> {
        Arc::make_mut(&mut self.0).get_mut(key).map(Arc::make_mut)
    }
    pub fn entry(&mut self, key: usize) -> Entry<'_> {
        Entry(Arc::make_mut(&mut self.0).entry(key))
    }
    pub fn contains_key(&self, key: &usize) -> bool {
        self.0.contains_key(key)
    }
    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn clear(&mut self) {
        *self = Self::default();
    }
    pub fn insert(&mut self, key: usize, data: FrameData) {
        Arc::make_mut(&mut self.0).insert(key, Arc::new(data));
    }
    pub fn remove(&mut self, key: &usize) -> Option<FrameData> {
        Arc::make_mut(&mut self.0)
            .remove(key)
            .map(Arc::unwrap_or_clone)
    }
    pub fn retain(&mut self, mut keep: impl FnMut(&usize, &FrameData) -> bool) {
        Arc::make_mut(&mut self.0).retain(|key, data| keep(key, data));
    }

    // Move or delete a range without copying the contents of the affected cels.
    pub fn reindex(&mut self, mut map: impl FnMut(usize) -> Option<usize>) {
        let current = Arc::unwrap_or_clone(std::mem::take(&mut self.0));
        self.0 = Arc::new(
            current
                .into_iter()
                .filter_map(|(i, data)| map(i).map(|n| (n, data)))
                .collect(),
        );
    }
}

pub struct Entry<'a>(btree_map::Entry<'a, usize, Arc<FrameData>>);

impl<'a> Entry<'a> {
    pub fn or_default(self) -> &'a mut FrameData {
        self.or_insert_with(FrameData::default)
    }
    pub fn or_insert_with(self, init: impl FnOnce() -> FrameData) -> &'a mut FrameData {
        Arc::make_mut(self.0.or_insert_with(|| Arc::new(init())))
    }
}

impl Index<&usize> for Keyframes {
    type Output = FrameData;
    fn index(&self, key: &usize) -> &Self::Output {
        &self.0[key]
    }
}
impl<'a> IntoIterator for &'a Keyframes {
    type Item = (&'a usize, &'a FrameData);
    type IntoIter = Iter<'a>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}
impl Extend<(usize, FrameData)> for Keyframes {
    fn extend<I: IntoIterator<Item = (usize, FrameData)>>(&mut self, iter: I) {
        Arc::make_mut(&mut self.0).extend(iter.into_iter().map(|(i, data)| (i, Arc::new(data))));
    }
}
impl FromIterator<(usize, FrameData)> for Keyframes {
    fn from_iter<I: IntoIterator<Item = (usize, FrameData)>>(iter: I) -> Self {
        let mut keys = Self::default();
        keys.extend(iter);
        keys
    }
}
impl From<BTreeMap<usize, FrameData>> for Keyframes {
    fn from(map: BTreeMap<usize, FrameData>) -> Self {
        map.into_iter().collect()
    }
}
impl<const N: usize> From<[(usize, FrameData); N]> for Keyframes {
    fn from(values: [(usize, FrameData); N]) -> Self {
        values.into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_cels_keep_the_original_json_and_binary_schema() {
        let map = BTreeMap::from([
            (1, FrameData::default()),
            (
                17,
                FrameData {
                    label: "حركة".into(),
                    ..Default::default()
                },
            ),
        ]);
        let keys = Keyframes::from(map.clone());
        let json = serde_json::to_vec(&map).unwrap();
        assert_eq!(serde_json::to_vec(&keys).unwrap(), json);
        assert_eq!(serde_json::from_slice::<Keyframes>(&json).unwrap(), keys);
        let binary = rmp_serde::to_vec_named(&map).unwrap();
        assert_eq!(rmp_serde::to_vec_named(&keys).unwrap(), binary);
        assert_eq!(rmp_serde::from_slice::<Keyframes>(&binary).unwrap(), keys);
    }

    #[test]
    fn editing_then_extending_a_hold_keeps_untouched_cels_shared_and_history_intact() {
        use crate::timeline_ops::{apply_frame_edit, FrameAction};
        let mut p = crate::AniProject::default();
        p.total_frames = 500;
        p.layers[0].exposure_end = 500;
        for i in 1..=500 {
            p.layers[0].keyframes.entry(i).or_default().label = format!("Pose {i}");
        }
        let old = p.clone();
        assert!(Arc::ptr_eq(
            &p.layers[0].keyframes.0,
            &old.layers[0].keyframes.0
        ));
        p.layers[0].keyframes.get_mut(&1).unwrap().label.clear();
        apply_frame_edit(&mut p, 0, 1, FrameAction::ExtendHold).unwrap();
        assert_eq!(old.layers[0].keyframes[&1].label, "Pose 1");
        assert!(p.layers[0].keyframes[&1].label.is_empty());
        for i in 2..=500 {
            assert!(std::ptr::eq(
                &old.layers[0].keyframes[&i],
                &p.layers[0].keyframes[&(i + 1)]
            ));
        }
        p.layers[0].keyframes.entry(51).or_default().label.push('!');
        assert_eq!(old.layers[0].keyframes[&50].label, "Pose 50");
    }
}
