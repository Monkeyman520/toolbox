use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use xxhash_rust::xxh64::xxh64;

use crate::anchor_table::{ANCHOR_COUNT, HASH_PROBE_STRIDE, anchor_at, table_index_of};
use crate::error::{ErrorCode, HashlineError, HashlineResult};
use crate::hasher::line_checksum;
use crate::store::{HashStore, path_key};

const BITSET_WORDS: usize = ANCHOR_COUNT.div_ceil(64);

#[derive(Debug, Clone)]
pub struct AnchorOwner {
    pub path: PathBuf,
    pub line_idx: usize,
}

#[derive(Debug, Clone)]
pub struct FileAnchorState {
    pub path: PathBuf,
    pub anchors: Vec<String>,
    pub checksums: Vec<u64>,
    pub last_used: u64,
    /// Map of 0-based line index -> checksum when that row was last served to the agent.
    pub served: HashMap<usize, u64>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
enum SidecarEvent {
    Allocate {
        path: String,
        anchors: Vec<String>,
        checksums: Vec<u64>,
        #[serde(default)]
        hash_bits: Option<u8>,
    },
    Free {
        path: String,
    },
    Clear,
}

pub struct AnchorRegistry {
    session_key: String,
    sidecar_path: PathBuf,
    cursor: usize,
    tick: u64,
    owned_count: usize,
    ever_minted_count: usize,
    owned_bits: Vec<u64>,
    ever_minted_bits: Vec<u64>,
    anchor_to_owner: HashMap<String, AnchorOwner>,
    files: HashMap<String, FileAnchorState>,
}

impl AnchorRegistry {
    pub fn new(state_dir: &Path, session_key: impl Into<String>) -> HashlineResult<Self> {
        let session_key = session_key.into();
        let sessions_dir = state_dir.join("sessions");
        fs::create_dir_all(&sessions_dir).map_err(|err| {
            HashlineError::new(
                ErrorCode::Access,
                format!(
                    "Failed to create sessions directory `{}`: {err}",
                    sessions_dir.display()
                ),
            )
        })?;
        let safe_name: String = session_key
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let sidecar_path = sessions_dir.join(format!("{safe_name}.registry.jsonl"));

        let seed_input = format!("{session_key}:{}", std::process::id());
        let cursor = (xxh64(seed_input.as_bytes(), 0x9E37_79B1_85EB_CA87) as usize) % ANCHOR_COUNT;

        let mut reg = Self {
            session_key,
            sidecar_path,
            cursor,
            tick: 0,
            owned_count: 0,
            ever_minted_count: 0,
            owned_bits: vec![0u64; BITSET_WORDS],
            ever_minted_bits: vec![0u64; BITSET_WORDS],
            anchor_to_owner: HashMap::new(),
            files: HashMap::new(),
        };
        reg.replay_sidecar()?;
        Ok(reg)
    }

    pub fn session_key(&self) -> &str {
        &self.session_key
    }

    pub fn allocated_count(&self) -> usize {
        self.owned_count
    }

    fn replay_sidecar(&mut self) -> HashlineResult<()> {
        if !self.sidecar_path.exists() {
            return Ok(());
        }
        let Ok(raw) = fs::read_to_string(&self.sidecar_path) else {
            return Ok(());
        };
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(ev) = serde_json::from_str::<SidecarEvent>(trimmed) else {
                continue;
            };
            match ev {
                SidecarEvent::Clear => {
                    self.clear_in_memory();
                }
                SidecarEvent::Free { path } => {
                    let pb = PathBuf::from(path);
                    self.free_path_in_memory(&pb);
                }
                SidecarEvent::Allocate {
                    path,
                    anchors,
                    checksums,
                    hash_bits,
                } => {
                    if hash_bits != Some(64) || anchors.len() != checksums.len() {
                        continue;
                    }
                    let pb = PathBuf::from(path);
                    self.free_path_in_memory(&pb);
                    let mut served = HashMap::with_capacity(checksums.len());
                    for (idx, &cs) in checksums.iter().enumerate() {
                        served.insert(idx, cs);
                    }
                    let mut valid = true;
                    for a in &anchors {
                        if let Ok(Some(tidx)) = table_index_of(a) {
                            if get_bit(&self.owned_bits, tidx) {
                                valid = false;
                                break;
                            }
                        } else {
                            valid = false;
                            break;
                        }
                    }
                    if !valid {
                        continue;
                    }
                    self.tick += 1;
                    for (line_idx, a) in anchors.iter().enumerate() {
                        if let Ok(Some(tidx)) = table_index_of(a) {
                            set_bit(&mut self.owned_bits, tidx);
                            self.owned_count += 1;
                            if !get_bit(&self.ever_minted_bits, tidx) {
                                set_bit(&mut self.ever_minted_bits, tidx);
                                self.ever_minted_count += 1;
                            }
                            self.anchor_to_owner.insert(
                                a.clone(),
                                AnchorOwner {
                                    path: pb.clone(),
                                    line_idx,
                                },
                            );
                        }
                    }
                    self.files.insert(
                        path_key(&pb),
                        FileAnchorState {
                            path: pb,
                            anchors,
                            checksums,
                            last_used: self.tick,
                            served,
                        },
                    );
                }
            }
        }
        Ok(())
    }

    fn append_sidecar(&self, event: &SidecarEvent) {
        if let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.sidecar_path)
            && let Ok(encoded) = serde_json::to_string(event)
        {
            let _ = writeln!(file, "{encoded}");
        }
    }

    fn clear_in_memory(&mut self) {
        self.owned_bits.fill(0);
        self.owned_count = 0;
        self.anchor_to_owner.clear();
        self.files.clear();
    }

    pub fn clear(&mut self) {
        self.clear_in_memory();
        let _ = fs::write(&self.sidecar_path, "");
        self.append_sidecar(&SidecarEvent::Clear);
    }

    pub fn free_path(&mut self, path: &Path) {
        if self.free_path_in_memory(path) {
            self.append_sidecar(&SidecarEvent::Free {
                path: path.to_string_lossy().into_owned(),
            });
        }
    }

    fn free_path_in_memory(&mut self, path: &Path) -> bool {
        let key = path_key(path);
        let Some(state) = self.files.remove(&key) else {
            return false;
        };
        for a in state.anchors {
            self.anchor_to_owner.remove(&a);
            if let Ok(Some(tidx)) = table_index_of(&a)
                && get_bit(&self.owned_bits, tidx)
            {
                clear_bit(&mut self.owned_bits, tidx);
                self.owned_count = self.owned_count.saturating_sub(1);
            }
        }
        true
    }

    fn mint_one(
        &mut self,
        exclude_key: Option<&str>,
        reclaimed: &mut Vec<PathBuf>,
    ) -> HashlineResult<String> {
        if self.owned_count >= ANCHOR_COUNT {
            self.reclaim_lru(1, exclude_key, reclaimed)?;
        }

        let prefer_fresh = (ANCHOR_COUNT - self.ever_minted_count) > (ANCHOR_COUNT / 64);
        if prefer_fresh {
            let max_probes = 128usize;
            let mut probe = self.cursor;
            for _ in 0..max_probes {
                if !get_bit(&self.owned_bits, probe) && !get_bit(&self.ever_minted_bits, probe) {
                    return self.claim_index(probe);
                }
                probe += HASH_PROBE_STRIDE;
                if probe >= ANCHOR_COUNT {
                    probe -= ANCHOR_COUNT;
                }
            }
        }

        let mut probe = self.cursor;
        for _ in 0..ANCHOR_COUNT {
            if !get_bit(&self.owned_bits, probe) {
                return self.claim_index(probe);
            }
            probe += HASH_PROBE_STRIDE;
            if probe >= ANCHOR_COUNT {
                probe -= ANCHOR_COUNT;
            }
        }

        Err(HashlineError::new(
            ErrorCode::FileTooLarge,
            format!("Session anchor pool ({ANCHOR_COUNT}) exhausted."),
        ))
    }

    fn claim_index(&mut self, idx: usize) -> HashlineResult<String> {
        let anchor = anchor_at(idx)?.to_string();
        set_bit(&mut self.owned_bits, idx);
        self.owned_count += 1;
        if !get_bit(&self.ever_minted_bits, idx) {
            set_bit(&mut self.ever_minted_bits, idx);
            self.ever_minted_count += 1;
        }
        let mut next = idx + HASH_PROBE_STRIDE;
        if next >= ANCHOR_COUNT {
            next -= ANCHOR_COUNT;
        }
        self.cursor = next;
        Ok(anchor)
    }

    fn reclaim_lru(
        &mut self,
        needed: usize,
        exclude_key: Option<&str>,
        reclaimed: &mut Vec<PathBuf>,
    ) -> HashlineResult<()> {
        let mut candidates: Vec<(u64, String, PathBuf)> = self
            .files
            .iter()
            .filter(|(k, _)| exclude_key.map(|ex| ex != k.as_str()).unwrap_or(true))
            .map(|(k, v)| (v.last_used, k.clone(), v.path.clone()))
            .collect();
        candidates.sort_by_key(|(ts, _, _)| *ts);

        for (_, key, pb) in candidates {
            if ANCHOR_COUNT - self.owned_count >= needed {
                break;
            }
            if self.free_path_in_memory(&pb) {
                self.append_sidecar(&SidecarEvent::Free {
                    path: pb.to_string_lossy().into_owned(),
                });
                reclaimed.push(pb);
            }
            let _ = key;
        }

        if ANCHOR_COUNT - self.owned_count < needed {
            return Err(HashlineError::new(
                ErrorCode::FileTooLarge,
                format!("File exceeds the {ANCHOR_COUNT}-line hashline session quota."),
            ));
        }
        Ok(())
    }

    /// Ensure anchors are allocated for `path` matching `lines` & `content_hash`.
    /// Reuses live session anchors when lines are unchanged or matches SQLite snapshot
    /// if anchors are unclaimed in this session. Returns `(anchors, reclaimed_paths)`.
    pub fn ensure_file_anchors(
        &mut self,
        store: &HashStore,
        path: &Path,
        lines: &[String],
        content_hash: u64,
    ) -> HashlineResult<(Vec<String>, Vec<PathBuf>)> {
        if lines.len() > ANCHOR_COUNT {
            return Err(HashlineError::new(
                ErrorCode::FileTooLarge,
                format!("File exceeds the {ANCHOR_COUNT}-line hashline limit."),
            ));
        }
        let key = path_key(path);
        let checksums: Vec<u64> = lines.iter().map(|l| line_checksum(l)).collect();
        let mut reclaimed = Vec::new();

        if let Some(existing) = self.files.get_mut(&key)
            && existing.checksums == checksums
        {
            self.tick += 1;
            existing.last_used = self.tick;
            return Ok((existing.anchors.clone(), reclaimed));
        }

        // Preserve any already-owned anchors for matching prefix/suffix lines if file drifted on disk.
        let prev_state = self.files.remove(&key);
        let mut prev_served_by_anchor: HashMap<String, u64> = HashMap::new();
        if let Some(prev) = &prev_state {
            for (idx, a) in prev.anchors.iter().enumerate() {
                if let Some(&cs) = prev.served.get(&idx) {
                    prev_served_by_anchor.insert(a.clone(), cs);
                }
            }
            for a in &prev.anchors {
                self.anchor_to_owner.remove(a);
                if let Ok(Some(tidx)) = table_index_of(a)
                    && get_bit(&self.owned_bits, tidx)
                {
                    clear_bit(&mut self.owned_bits, tidx);
                    self.owned_count = self.owned_count.saturating_sub(1);
                }
            }
        }

        // Try restoring from SQLite snapshot when content_hash matches and all anchors are unclaimed.
        if prev_state.is_none()
            && let Ok(Some(snap)) = store.get_snapshot(path)
            && snap.content_hash == content_hash
            && snap.checksums == checksums
        {
            let mut all_free = true;
            let mut idxs = Vec::with_capacity(snap.anchors.len());
            let mut seen = HashSet::with_capacity(snap.anchors.len());
            for a in &snap.anchors {
                match table_index_of(a)? {
                    Some(tidx) if !get_bit(&self.owned_bits, tidx) && seen.insert(tidx) => {
                        idxs.push(tidx);
                    }
                    _ => {
                        all_free = false;
                        break;
                    }
                }
            }
            if all_free {
                for tidx in idxs {
                    set_bit(&mut self.owned_bits, tidx);
                    self.owned_count += 1;
                    if !get_bit(&self.ever_minted_bits, tidx) {
                        set_bit(&mut self.ever_minted_bits, tidx);
                        self.ever_minted_count += 1;
                    }
                }
                let mut served = HashMap::new();
                for (i, a) in snap.anchors.iter().enumerate() {
                    self.anchor_to_owner.insert(
                        a.clone(),
                        AnchorOwner {
                            path: path.to_path_buf(),
                            line_idx: i,
                        },
                    );
                    // Restored snapshot ownership counts as shown after restart (per upstream spec).
                    served.insert(i, checksums[i]);
                }
                self.tick += 1;
                self.files.insert(
                    key,
                    FileAnchorState {
                        path: path.to_path_buf(),
                        anchors: snap.anchors.clone(),
                        checksums,
                        last_used: self.tick,
                        served,
                    },
                );
                self.append_sidecar(&SidecarEvent::Allocate {
                    path: path.to_string_lossy().into_owned(),
                    anchors: snap.anchors.clone(),
                    checksums: snap.checksums,
                    hash_bits: Some(64),
                });
                return Ok((snap.anchors, reclaimed));
            }
        }

        let mut new_anchors: Vec<Option<String>> = vec![None; lines.len()];
        let mut new_served: HashMap<usize, u64> = HashMap::new();

        // Positional prefix/suffix survival if this file previously had anchors in this session.
        if let Some(prev) = prev_state {
            let mut prefix = 0usize;
            while prefix < prev.checksums.len()
                && prefix < checksums.len()
                && prev.checksums[prefix] == checksums[prefix]
            {
                let a = prev.anchors[prefix].clone();
                if let Some(tidx) = table_index_of(&a)?
                    && !get_bit(&self.owned_bits, tidx)
                {
                    set_bit(&mut self.owned_bits, tidx);
                    self.owned_count += 1;
                    if let Some(&served_cs) = prev_served_by_anchor.get(&a)
                        && served_cs == checksums[prefix]
                    {
                        new_served.insert(prefix, served_cs);
                    }
                    new_anchors[prefix] = Some(a);
                }
                prefix += 1;
            }
            let mut suffix = 0usize;
            while suffix < (prev.checksums.len() - prefix) && suffix < (checksums.len() - prefix) {
                let old_i = prev.checksums.len() - 1 - suffix;
                let new_i = checksums.len() - 1 - suffix;
                if prev.checksums[old_i] != checksums[new_i] {
                    break;
                }
                let a = prev.anchors[old_i].clone();
                if let Some(tidx) = table_index_of(&a)?
                    && !get_bit(&self.owned_bits, tidx)
                {
                    set_bit(&mut self.owned_bits, tidx);
                    self.owned_count += 1;
                    if let Some(&served_cs) = prev_served_by_anchor.get(&a)
                        && served_cs == checksums[new_i]
                    {
                        new_served.insert(new_i, served_cs);
                    }
                    new_anchors[new_i] = Some(a);
                }
                suffix += 1;
            }
        }

        let need_mint = new_anchors.iter().filter(|a| a.is_none()).count();
        if ANCHOR_COUNT - self.owned_count < need_mint {
            self.reclaim_lru(need_mint, Some(&key), &mut reclaimed)?;
        }

        let mut finalized = Vec::with_capacity(lines.len());
        for slot in new_anchors {
            match slot {
                Some(a) => finalized.push(a),
                None => finalized.push(self.mint_one(Some(&key), &mut reclaimed)?),
            }
        }

        for (i, a) in finalized.iter().enumerate() {
            self.anchor_to_owner.insert(
                a.clone(),
                AnchorOwner {
                    path: path.to_path_buf(),
                    line_idx: i,
                },
            );
        }

        self.tick += 1;
        self.files.insert(
            key,
            FileAnchorState {
                path: path.to_path_buf(),
                anchors: finalized.clone(),
                checksums: checksums.clone(),
                last_used: self.tick,
                served: new_served,
            },
        );
        let _ = store.save_snapshot(path, content_hash, &finalized, &checksums);
        self.append_sidecar(&SidecarEvent::Allocate {
            path: path.to_string_lossy().into_owned(),
            anchors: finalized.clone(),
            checksums,
            hash_bits: Some(64),
        });

        Ok((finalized, reclaimed))
    }

    /// Commit an edit across one or more disjoint spans:
    /// `spans` is sorted ascending as `(old_start, old_end_excl, new_count)`.
    /// Lines outside all edited spans keep their allocated anchors unconditionally.
    /// Inside each span, lines whose checksum matches at the same relative position survive;
    /// genuinely new/changed lines receive freshly minted anchors.
    pub fn commit_edited_spans(
        &mut self,
        store: &HashStore,
        path: &Path,
        new_lines: &[String],
        new_content_hash: u64,
        spans: &[(usize, usize, usize)],
    ) -> HashlineResult<(Vec<String>, Vec<PathBuf>)> {
        if new_lines.len() > ANCHOR_COUNT {
            return Err(HashlineError::new(
                ErrorCode::FileTooLarge,
                format!("File exceeds the {ANCHOR_COUNT}-line hashline limit."),
            ));
        }

        let key = path_key(path);
        let new_checksums: Vec<u64> = new_lines.iter().map(|l| line_checksum(l)).collect();
        let mut reclaimed = Vec::new();

        let prev = self.files.remove(&key);
        let mut prev_anchors = Vec::new();
        let mut prev_checksums = Vec::new();
        let mut prev_served: HashMap<usize, u64> = HashMap::new();

        if let Some(p) = prev {
            for a in &p.anchors {
                self.anchor_to_owner.remove(a);
                if let Ok(Some(tidx)) = table_index_of(a)
                    && get_bit(&self.owned_bits, tidx)
                {
                    clear_bit(&mut self.owned_bits, tidx);
                    self.owned_count = self.owned_count.saturating_sub(1);
                }
            }
            prev_anchors = p.anchors;
            prev_checksums = p.checksums;
            prev_served = p.served;
        }

        let mut planned: Vec<Option<String>> = vec![None; new_lines.len()];
        let mut new_served: HashMap<usize, u64> = HashMap::new();

        let mut old_cursor = 0usize;
        let mut new_cursor = 0usize;

        for &(span_old_start, span_old_end, span_new_len) in spans {
            // Unchanged region before span: keep anchors unconditionally.
            let unchanged_len = span_old_start.saturating_sub(old_cursor);
            for offset in 0..unchanged_len {
                let oi = old_cursor + offset;
                let ni = new_cursor + offset;
                if oi < prev_anchors.len() && ni < planned.len() {
                    let a = prev_anchors[oi].clone();
                    if let Some(tidx) = table_index_of(&a)?
                        && !get_bit(&self.owned_bits, tidx)
                    {
                        set_bit(&mut self.owned_bits, tidx);
                        self.owned_count += 1;
                        planned[ni] = Some(a);
                        if let Some(&served_cs) = prev_served.get(&oi)
                            && served_cs == new_checksums[ni]
                        {
                            new_served.insert(ni, served_cs);
                        }
                    }
                }
            }
            new_cursor += unchanged_len;

            // Inside edited span: positional survival only where checksum is unchanged.
            let old_span_len = span_old_end.saturating_sub(span_old_start);
            let min_len = old_span_len.min(span_new_len);
            for offset in 0..min_len {
                let oi = span_old_start + offset;
                let ni = new_cursor + offset;
                if oi < prev_checksums.len()
                    && ni < new_checksums.len()
                    && prev_checksums[oi] == new_checksums[ni]
                {
                    let a = prev_anchors[oi].clone();
                    if let Some(tidx) = table_index_of(&a)?
                        && !get_bit(&self.owned_bits, tidx)
                    {
                        set_bit(&mut self.owned_bits, tidx);
                        self.owned_count += 1;
                        planned[ni] = Some(a);
                        new_served.insert(ni, new_checksums[ni]);
                    }
                }
            }

            old_cursor = span_old_end;
            new_cursor += span_new_len;
        }

        // Trailing unchanged region after last span.
        while old_cursor < prev_anchors.len() && new_cursor < planned.len() {
            let a = prev_anchors[old_cursor].clone();
            if let Some(tidx) = table_index_of(&a)?
                && !get_bit(&self.owned_bits, tidx)
            {
                set_bit(&mut self.owned_bits, tidx);
                self.owned_count += 1;
                planned[new_cursor] = Some(a);
                if let Some(&served_cs) = prev_served.get(&old_cursor)
                    && served_cs == new_checksums[new_cursor]
                {
                    new_served.insert(new_cursor, served_cs);
                }
            }
            old_cursor += 1;
            new_cursor += 1;
        }

        let need_mint = planned.iter().filter(|x| x.is_none()).count();
        if ANCHOR_COUNT - self.owned_count < need_mint {
            self.reclaim_lru(need_mint, Some(&key), &mut reclaimed)?;
        }

        let mut finalized = Vec::with_capacity(new_lines.len());
        for slot in planned {
            match slot {
                Some(a) => finalized.push(a),
                None => finalized.push(self.mint_one(Some(&key), &mut reclaimed)?),
            }
        }

        for (i, a) in finalized.iter().enumerate() {
            self.anchor_to_owner.insert(
                a.clone(),
                AnchorOwner {
                    path: path.to_path_buf(),
                    line_idx: i,
                },
            );
        }

        self.tick += 1;
        self.files.insert(
            key,
            FileAnchorState {
                path: path.to_path_buf(),
                anchors: finalized.clone(),
                checksums: new_checksums.clone(),
                last_used: self.tick,
                served: new_served,
            },
        );
        let _ = store.save_snapshot(path, new_content_hash, &finalized, &new_checksums);
        self.append_sidecar(&SidecarEvent::Allocate {
            path: path.to_string_lossy().into_owned(),
            anchors: finalized.clone(),
            checksums: new_checksums,
            hash_bits: Some(64),
        });

        Ok((finalized, reclaimed))
    }

    /// Restore explicit anchors (e.g. during `undo_last_change`) when available;
    /// falls back to minting if any anchor was reused elsewhere.
    pub fn restore_anchors(
        &mut self,
        store: &HashStore,
        path: &Path,
        lines: &[String],
        content_hash: u64,
        preferred_anchors: &[String],
    ) -> HashlineResult<(Vec<String>, Vec<PathBuf>)> {
        let key = path_key(path);
        self.free_path_in_memory(path);
        let checksums: Vec<u64> = lines.iter().map(|l| line_checksum(l)).collect();
        let mut reclaimed = Vec::new();
        let mut finalized = Vec::with_capacity(lines.len());

        for i in 0..lines.len() {
            let mut claimed = None;
            if let Some(a) = preferred_anchors.get(i)
                && let Some(tidx) = table_index_of(a)?
                && !get_bit(&self.owned_bits, tidx)
            {
                set_bit(&mut self.owned_bits, tidx);
                self.owned_count += 1;
                if !get_bit(&self.ever_minted_bits, tidx) {
                    set_bit(&mut self.ever_minted_bits, tidx);
                    self.ever_minted_count += 1;
                }
                claimed = Some(a.clone());
            }
            match claimed {
                Some(a) => finalized.push(a),
                None => finalized.push(self.mint_one(Some(&key), &mut reclaimed)?),
            }
        }

        let mut served = HashMap::with_capacity(lines.len());
        for (i, a) in finalized.iter().enumerate() {
            self.anchor_to_owner.insert(
                a.clone(),
                AnchorOwner {
                    path: path.to_path_buf(),
                    line_idx: i,
                },
            );
            served.insert(i, checksums[i]);
        }

        self.tick += 1;
        self.files.insert(
            key,
            FileAnchorState {
                path: path.to_path_buf(),
                anchors: finalized.clone(),
                checksums: checksums.clone(),
                last_used: self.tick,
                served,
            },
        );
        let _ = store.save_snapshot(path, content_hash, &finalized, &checksums);
        self.append_sidecar(&SidecarEvent::Allocate {
            path: path.to_string_lossy().into_owned(),
            anchors: finalized.clone(),
            checksums,
            hash_bits: Some(64),
        });

        Ok((finalized, reclaimed))
    }

    pub fn mark_served(&mut self, path: &Path, line_indices: &[usize]) {
        let key = path_key(path);
        if let Some(state) = self.files.get_mut(&key) {
            for &idx in line_indices {
                if let Some(&cs) = state.checksums.get(idx) {
                    state.served.insert(idx, cs);
                }
            }
        }
    }

    pub fn is_line_served_with_checksum(
        &self,
        path: &Path,
        line_idx: usize,
        current_checksum: u64,
    ) -> bool {
        let key = path_key(path);
        self.files
            .get(&key)
            .and_then(|s| s.served.get(&line_idx))
            .map(|&served_cs| served_cs == current_checksum)
            .unwrap_or(false)
    }

    pub fn resolve_anchor(&self, anchor: &str) -> Option<&AnchorOwner> {
        self.anchor_to_owner.get(anchor)
    }

    pub fn file_state(&self, path: &Path) -> Option<&FileAnchorState> {
        self.files.get(&path_key(path))
    }

    pub fn owned_anchor_set_for_file(&self, path: &Path) -> HashSet<String> {
        self.files
            .get(&path_key(path))
            .map(|s| s.anchors.iter().cloned().collect())
            .unwrap_or_default()
    }
}

fn get_bit(bits: &[u64], idx: usize) -> bool {
    (bits[idx >> 6] >> (idx & 63)) & 1 != 0
}

fn set_bit(bits: &mut [u64], idx: usize) {
    bits[idx >> 6] |= 1u64 << (idx & 63);
}

fn clear_bit(bits: &mut [u64], idx: usize) {
    bits[idx >> 6] &= !(1u64 << (idx & 63));
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn allocates_distinct_anchors_for_identical_lines_and_isolates_sessions() {
        let dir = TempDir::new().unwrap();
        let store = HashStore::open(dir.path()).unwrap();
        let file = dir.path().join("dup.txt");
        let lines = vec!["same".to_string(), "same".to_string(), "same".to_string()];

        let mut reg_a = AnchorRegistry::new(dir.path(), "sess-a").unwrap();
        let (anchors_a, _) = reg_a
            .ensure_file_anchors(&store, &file, &lines, 42)
            .unwrap();
        assert_eq!(anchors_a.len(), 3);
        assert_ne!(anchors_a[0], anchors_a[1]);
        assert_ne!(anchors_a[1], anchors_a[2]);
        assert_eq!(reg_a.resolve_anchor(&anchors_a[1]).unwrap().line_idx, 1);

        let reg_b = AnchorRegistry::new(dir.path(), "sess-b").unwrap();
        assert!(reg_b.resolve_anchor(&anchors_a[0]).is_none());
    }

    #[test]
    fn preserves_outer_anchors_across_edited_span() {
        let dir = TempDir::new().unwrap();
        let store = HashStore::open(dir.path()).unwrap();
        let file = dir.path().join("edit.txt");
        let initial = vec!["top".into(), "mid".into(), "bot".into()];

        let mut reg = AnchorRegistry::new(dir.path(), "sess-edit").unwrap();
        let (a1, _) = reg.ensure_file_anchors(&store, &file, &initial, 1).unwrap();
        let updated = vec!["top".into(), "mid-a".into(), "mid-b".into(), "bot".into()];
        let (a2, _) = reg
            .commit_edited_spans(&store, &file, &updated, 2, &[(1, 2, 2)])
            .unwrap();
        assert_eq!(a2[0], a1[0]);
        assert_eq!(a2[3], a1[2]);
        assert_ne!(a2[1], a1[1]);
        assert_ne!(a2[2], a1[1]);
        assert!(reg.resolve_anchor(&a1[1]).is_none());
    }

    #[test]
    fn ignores_legacy_unversioned_sidecar_and_replays_v64_sidecar() {
        let dir = TempDir::new().unwrap();
        let store = HashStore::open(dir.path()).unwrap();
        let file = dir.path().join("sidecar.txt");
        let lines = vec!["alpha".to_string(), "beta".to_string()];

        // Seed a legacy unversioned 32-bit sidecar entry (missing `hash_bits`).
        let sessions = dir.path().join("sessions");
        fs::create_dir_all(&sessions).unwrap();
        let legacy_anchor_0 = anchor_at(0).unwrap();
        let legacy_anchor_1 = anchor_at(1).unwrap();
        let legacy_line = serde_json::json!({
            "op": "allocate",
            "path": file.to_string_lossy(),
            "anchors": [legacy_anchor_0, legacy_anchor_1],
            "checksums": [12345u32, 67890u32],
        });
        fs::write(
            sessions.join("legacy-sess.registry.jsonl"),
            format!("{legacy_line}\n"),
        )
        .unwrap();

        let mut reg1 = AnchorRegistry::new(dir.path(), "legacy-sess").unwrap();
        // Legacy unversioned entry MUST be ignored.
        assert!(reg1.file_state(&file).is_none());
        assert!(reg1.resolve_anchor(legacy_anchor_0).is_none());

        // New allocation writes `hash_bits: 64` and replays cleanly on a new registry instance.
        let (anchors, _) = reg1
            .ensure_file_anchors(&store, &file, &lines, 0xABCD_EF01_2345_6789)
            .unwrap();
        let reg2 = AnchorRegistry::new(dir.path(), "legacy-sess").unwrap();
        assert_eq!(reg2.resolve_anchor(&anchors[0]).unwrap().line_idx, 0);
        assert_eq!(reg2.resolve_anchor(&anchors[1]).unwrap().line_idx, 1);
        assert!(reg2.is_line_served_with_checksum(&file, 0, line_checksum("alpha")));
    }
}
