// Experiment only. Sorted pages with an Arc per page, a flat directory and no rebalancing.
#[derive(Clone, Default)]
struct MemoryPartition {
    pages: Vec<Arc<Vec<KvPair>>>,
}
impl MemoryPartition {
    fn page(&self, key: &[u8]) -> usize {
        self.pages
            .partition_point(|p| p[0].0.as_slice() <= key)
            .saturating_sub(1)
    }
    fn get(&self, key: &[u8]) -> Option<&Vec<u8>> {
        let p = self.pages.get(self.page(key))?;
        let i = p.binary_search_by(|pair| pair.0.as_slice().cmp(key)).ok()?;
        Some(&p[i].1)
    }
    fn insert(&mut self, key: Vec<u8>, value: Vec<u8>) {
        if self.pages.is_empty() {
            self.pages.push(Arc::new(vec![(key, value)]));
            return;
        }
        let index = self.page(&key);
        let p = Arc::make_mut(&mut self.pages[index]);
        match p.binary_search_by(|pair| pair.0.cmp(&key)) {
            Ok(i) => p[i].1 = value,
            Err(i) => p.insert(i, (key, value)),
        }
        if p.len() > 128 {
            let tail = p.split_off(64);
            self.pages.insert(index + 1, Arc::new(tail));
        }
    }
    fn remove(&mut self, key: &[u8]) {
        let index = self.page(key);
        let Some(p) = self.pages.get_mut(index) else {
            return;
        };
        if let Ok(i) = p.binary_search_by(|pair| pair.0.as_slice().cmp(key)) {
            Arc::make_mut(p).remove(i);
            if p.is_empty() {
                self.pages.remove(index);
            }
        }
    }
    fn range(&self, range: std::ops::Range<Vec<u8>>) -> impl Iterator<Item = &KvPair> {
        let start = self.page(&range.start);
        let offset = self
            .pages
            .get(start)
            .map_or(0, |p| p.partition_point(|kv| kv.0 < range.start));
        self.pages[start..]
            .iter()
            .flat_map(|p| p.iter())
            .skip(offset)
            .take_while(move |kv| kv.0 < range.end)
    }
}
