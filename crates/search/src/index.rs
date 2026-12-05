//! One tantivy index of one context: schema, writes, and queries.

use std::collections::{BTreeSet, HashMap};
use std::ops::Bound;
use std::sync::{Mutex, PoisonError};
use std::thread::{Builder, JoinHandle};

use calimero_primitives::search::{
    SearchDoc, SearchFieldKind, SearchFilter, SearchHit, SearchIndexSchema, SearchMode,
    SearchOrder, SearchRequest, SearchResponse, SearchValue,
};
use eyre::{bail, eyre, Result as EyreResult};
use serde::{Deserialize, Serialize};
use tantivy::collector::{Count, TopDocs};
use tantivy::indexer::IndexWriterOptions;
use tantivy::query::{
    AllQuery, BooleanQuery, BoostQuery, ConstScoreQuery, FuzzyTermQuery, Occur, PhraseQuery, Query,
    RangeQuery, TermQuery,
};
use tantivy::schema::{
    Field, IndexRecordOption, Schema, TextFieldIndexing, TextOptions, Value, FAST, INDEXED, STORED,
    STRING,
};
use tantivy::snippet::SnippetGenerator;
use tantivy::{
    Directory, DocAddress, Index, IndexReader, IndexSettings, IndexWriter, Order, ReloadPolicy,
    Score, Searcher, TantivyDocument, Term,
};

use crate::tokenize::{self, TOKENIZER_VERSION};

/// Largest page a query may ask for.
pub const MAX_LIMIT: u32 = 100;

/// Deepest a cursor may page.
pub const MAX_CURSOR: u32 = 10_000;

/// Longest query text accepted, in bytes.
pub const MAX_QUERY_LEN: usize = 256;

/// Most distinct words a [`SearchMode::Any`] query matches with: the first ones of the text
/// count and the rest are left out, so free text pasted whole stays one bounded query.
pub const MAX_ANY_WORDS: usize = 32;

/// Most words a half-typed word is completed to when marking it in a snippet.
const MAX_SNIPPET_COMPLETIONS: usize = 64;

/// Writer arena per open index: tantivy's floor.
pub const WRITER_MEMORY: usize = 15_000_000;

/// Layout of `CommitMeta`. An index committed under another format (or
/// whose payload does not decode) opens as [`OpenState::Stale`] and is rebuilt
/// from state, which is the whole migration story for the index: it is
/// derived data.
pub const FORMAT_VERSION: u32 = 2;

/// A document's digest: SHA-256 over its id and fields, length-prefixed, in the order given.
/// Equal documents have equal digests, so a caller re-indexes a document only when it differs.
#[must_use]
pub fn doc_digest(doc: &SearchDoc) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(b"calimero.search.doc.v1\0");
    h.update(doc.id);
    let mut part = |bytes: &[u8]| {
        h.update((bytes.len() as u64).to_be_bytes());
        h.update(bytes);
    };
    for (name, value) in &doc.fields {
        part(name.as_bytes());
        match value {
            SearchValue::Str(s) => {
                part(b"s");
                part(s.as_bytes());
            }
            SearchValue::U64(v) => {
                part(b"u");
                part(&v.to_be_bytes());
            }
        }
    }
    h.finalize().into()
}

/// Knobs that change what an index stores (the benchmark flips them).
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SchemaOptions {
    /// Store text fields in the doc store, for snippets.
    pub store_text: bool,
    /// Honour `infix: true` (index trigrams).
    pub trigrams: bool,
}

impl Default for SchemaOptions {
    fn default() -> Self {
        Self {
            store_text: true,
            trigrams: true,
        }
    }
}

/// What an index records in every commit's payload.
#[derive(Debug, Deserialize, PartialEq, Serialize)]
struct CommitMeta {
    format: u32,
    /// Every change up to and including this seq is in the index (the node
    /// passes the app's applied log index).
    seq: u64,
    /// A state root the caller records with the commit (the node passes
    /// zeros: its indexes live in memory and are rebuilt, never reopened).
    root: [u8; 32],
    tokenizer: u32,
    options: SchemaOptions,
    schema: SearchIndexSchema,
}

/// How [`ContextIndex::open`] found the index.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OpenState {
    /// It was current and is ready.
    Current,
    /// There was none; it is empty and needs a full build from state.
    Created,
    /// There was one under another schema, tokenizer or options; the caller
    /// must wipe it and open again.
    Stale,
}

struct TextField {
    words: Field,
    tri: Option<Field>,
    boost: f32,
}

struct Fields {
    id: Field,
    digest: Field,
    text: Vec<TextField>,
    by_name: HashMap<String, (SearchFieldKind, Field, Option<Field>)>,
}

fn build_schema(def: &SearchIndexSchema, opts: SchemaOptions) -> Schema {
    let mut b = Schema::builder();
    let _ = b.add_bytes_field("_id", INDEXED | STORED | FAST);
    // The document's digest (`doc_digest`), so an index kept on disk is brought up to
    // a state by re-indexing only the documents whose digest differs (`digests`).
    let _ = b.add_bytes_field("_h", FAST);
    for field in &def.fields {
        match &field.kind {
            SearchFieldKind::Text { infix, .. } => {
                let indexing = TextFieldIndexing::default()
                    .set_tokenizer(tokenize::WORDS)
                    .set_index_option(IndexRecordOption::WithFreqsAndPositions);
                let mut options = TextOptions::default().set_indexing_options(indexing);
                if opts.store_text {
                    options = options.set_stored();
                }
                let _ = b.add_text_field(&field.name, options);
                if *infix && opts.trigrams {
                    let tri = TextFieldIndexing::default()
                        .set_tokenizer(tokenize::TRIGRAMS)
                        .set_index_option(IndexRecordOption::WithFreqsAndPositions);
                    let _ = b.add_text_field(
                        &format!("{}._tri", field.name),
                        TextOptions::default().set_indexing_options(tri),
                    );
                }
            }
            SearchFieldKind::Keyword => {
                let _ = b.add_text_field(&field.name, STRING | FAST);
            }
            SearchFieldKind::U64 => {
                let _ = b.add_u64_field(&field.name, INDEXED | FAST);
            }
        }
    }
    b.build()
}

fn resolve_fields(schema: &Schema, def: &SearchIndexSchema) -> EyreResult<Fields> {
    let id = schema.get_field("_id")?;
    let digest = schema.get_field("_h")?;
    let mut text = Vec::new();
    let mut by_name = HashMap::new();
    for field in &def.fields {
        let main = schema.get_field(&field.name)?;
        let tri = match field.kind {
            SearchFieldKind::Text { .. } => schema.get_field(&format!("{}._tri", field.name)).ok(),
            _ => None,
        };
        if let SearchFieldKind::Text { weight, .. } = field.kind {
            text.push(TextField {
                words: main,
                tri,
                boost: weight as f32 / 100.0,
            });
        }
        let _ = by_name.insert(field.name.clone(), (field.kind.clone(), main, tri));
    }
    Ok(Fields {
        id,
        digest,
        text,
        by_name,
    })
}

/// One `(context, index)` pair's tantivy index.
pub struct ContextIndex {
    def: SearchIndexSchema,
    opts: SchemaOptions,
    index: Index,
    fields: Fields,
    reader: IndexReader,
    writer: Mutex<Option<IndexWriter<TantivyDocument>>>,
    /// A writer [`ContextIndex::release_writer`] let go of, finishing its merges on a
    /// thread of its own; locked only under `writer`.
    closing: Mutex<Option<JoinHandle<EyreResult<()>>>>,
    committed: Mutex<(u64, [u8; 32])>,
}

impl ContextIndex {
    /// Open `def` in `dir`, creating it if absent.
    ///
    /// # Errors
    /// A tantivy or store failure.
    pub fn open(
        dir: Box<dyn Directory>,
        def: &SearchIndexSchema,
        opts: SchemaOptions,
    ) -> EyreResult<(Option<Self>, OpenState)> {
        let exists = Index::exists(&*dir)?;
        let (index, state) = if exists {
            let index = Index::open(dir)?;
            let meta: Option<CommitMeta> = index
                .load_metas()?
                .payload
                .as_deref()
                .and_then(|p| serde_json::from_str(p).ok());
            let current = meta.as_ref().is_some_and(|m| {
                m.format == FORMAT_VERSION
                    && m.tokenizer == TOKENIZER_VERSION
                    && m.options == opts
                    && m.schema == *def
            });
            if !current {
                return Ok((None, OpenState::Stale));
            }
            (index, OpenState::Current)
        } else {
            let index = Index::create(dir, build_schema(def, opts), IndexSettings::default())?;
            (index, OpenState::Created)
        };
        tokenize::register(&index);
        let fields = resolve_fields(&index.schema(), def)?;
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()?;
        let this = Self {
            def: def.clone(),
            opts,
            index,
            fields,
            reader,
            writer: Mutex::new(None),
            closing: Mutex::new(None),
            committed: Mutex::new((0, [0; 32])),
        };
        if state == OpenState::Created {
            // Record the schema right away, so the index can be reopened for a
            // query before anything was ever written to it. Opening leaves no
            // writer open: the first write opens one.
            this.commit(0, [0; 32])?;
            this.close_writer()?;
        } else if let Some(meta) = this.read_payload()? {
            *this
                .committed
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = (meta.seq, meta.root);
        }
        Ok((Some(this), state))
    }

    /// Open whatever index `dir` holds, under the schema its last commit
    /// recorded — the query path's open, which has no app to ask.
    ///
    /// # Errors
    /// A tantivy or store failure.
    pub fn open_existing(dir: Box<dyn Directory>) -> EyreResult<Option<Self>> {
        if !Index::exists(&*dir)? {
            return Ok(None);
        }
        let index = Index::open(dir.box_clone())?;
        let Some(meta) = index
            .load_metas()?
            .payload
            .as_deref()
            .and_then(|p| serde_json::from_str::<CommitMeta>(p).ok())
        else {
            return Ok(None);
        };
        drop(index);
        match Self::open(dir, &meta.schema, meta.options)? {
            (Some(this), OpenState::Current) => Ok(Some(this)),
            _ => Ok(None),
        }
    }

    fn read_payload(&self) -> EyreResult<Option<CommitMeta>> {
        Ok(self
            .index
            .load_metas()?
            .payload
            .as_deref()
            .and_then(|p| serde_json::from_str(p).ok()))
    }

    /// The schema this index was opened under.
    #[must_use]
    pub fn schema_def(&self) -> &SearchIndexSchema {
        &self.def
    }

    /// The seq the last commit covers.
    #[must_use]
    pub fn committed_seq(&self) -> u64 {
        self.committed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .0
    }

    /// The state root the last commit recorded.
    #[must_use]
    pub fn committed_root(&self) -> [u8; 32] {
        self.committed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .1
    }

    fn with_writer<T>(
        &self,
        f: impl FnOnce(&mut IndexWriter<TantivyDocument>) -> EyreResult<T>,
    ) -> EyreResult<T> {
        let mut guard = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.is_none() {
            // A released writer still holds the index's lock until its merges end.
            self.finish_closing()?;
            let options = IndexWriterOptions::builder()
                .memory_budget_per_thread(WRITER_MEMORY)
                .num_worker_threads(1)
                .num_merge_threads(1)
                .build();
            *guard = Some(self.index.writer_with_options(options)?);
        }
        let writer = guard.as_mut().ok_or_else(|| eyre!("writer vanished"))?;
        f(writer)
    }

    /// Drop the writer (its arena and threads) until the next write needs it.
    ///
    /// # Errors
    /// A failure while waiting for its merges.
    pub fn close_writer(&self) -> EyreResult<()> {
        let mut guard = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        self.finish_closing()?;
        if let Some(writer) = guard.take() {
            close(writer, &self.reader)?;
        }
        Ok(())
    }

    /// Let go of the writer without waiting for the merges its commits started: a
    /// thread of its own finishes them, then the writer's threads and arena go. The
    /// next write (or [`ContextIndex::close_writer`]) waits for that first, so at most
    /// one writer of this index is open or closing at a time. Changes not committed
    /// go with it.
    ///
    /// # Errors
    /// No thread to close it on (it is dropped then, its merges abandoned).
    pub fn release_writer(&self) -> EyreResult<()> {
        // No writer is closing while one is open: `with_writer` waited for it.
        let mut guard = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(writer) = guard.take() else {
            return Ok(());
        };
        let reader = self.reader.clone();
        let handle = Builder::new()
            .name("search-writer-close".to_owned())
            .spawn(move || close(writer, &reader))?;
        *self.closing.lock().unwrap_or_else(PoisonError::into_inner) = Some(handle);
        Ok(())
    }

    /// Wait for a released writer to finish closing. Called under `writer`.
    fn finish_closing(&self) -> EyreResult<()> {
        let handle = self
            .closing
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        match handle {
            Some(handle) => handle
                .join()
                .map_err(|_| eyre!("closing a search writer panicked"))?,
            None => Ok(()),
        }
    }

    /// Whether a writer is open (a released one still closing is not).
    #[must_use]
    pub fn has_writer(&self) -> bool {
        self.writer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }

    fn id_term(&self, id: &[u8; 32]) -> Term {
        Term::from_field_bytes(self.fields.id, id)
    }

    fn to_document(&self, doc: &SearchDoc) -> TantivyDocument {
        let mut out = TantivyDocument::default();
        out.add_bytes(self.fields.id, &doc.id[..]);
        out.add_bytes(self.fields.digest, &doc_digest(doc)[..]);
        for (name, value) in &doc.fields {
            let Some((kind, main, tri)) = self.fields.by_name.get(name) else {
                continue;
            };
            match (kind, value) {
                (SearchFieldKind::Text { .. }, SearchValue::Str(s)) => {
                    out.add_text(*main, s);
                    if let Some(tri) = tri {
                        out.add_text(*tri, s);
                    }
                }
                (SearchFieldKind::Keyword, SearchValue::Str(s)) => out.add_text(*main, s),
                (SearchFieldKind::U64, SearchValue::U64(v)) => out.add_u64(*main, *v),
                _ => {}
            }
        }
        out
    }

    /// Replace the document of every id: delete by id, then add the new one if
    /// there is one. Idempotent, so a replayed id is harmless.
    ///
    /// # Errors
    /// A tantivy failure.
    pub fn apply<'a>(
        &self,
        changes: impl IntoIterator<Item = (&'a [u8; 32], Option<&'a SearchDoc>)>,
    ) -> EyreResult<usize> {
        self.with_writer(|writer| {
            let mut n = 0;
            for (id, doc) in changes {
                let _ = writer.delete_term(self.id_term(id));
                if let Some(doc) = doc {
                    let _ = writer.add_document(self.to_document(doc))?;
                }
                n += 1;
            }
            Ok(n)
        })
    }

    /// Drop every document (a full rebuild's first step).
    ///
    /// # Errors
    /// A tantivy failure.
    pub fn clear(&self) -> EyreResult<()> {
        self.with_writer(|writer| {
            let _ = writer.delete_all_documents()?;
            Ok(())
        })
    }

    /// Commit, recording that it covers every change through `seq` and
    /// reflects state root `root`, and make it searchable.
    ///
    /// # Errors
    /// A tantivy failure.
    pub fn commit(&self, seq: u64, root: [u8; 32]) -> EyreResult<()> {
        let payload = serde_json::to_string(&CommitMeta {
            format: FORMAT_VERSION,
            seq,
            root,
            tokenizer: TOKENIZER_VERSION,
            options: self.opts,
            schema: self.def.clone(),
        })?;
        self.with_writer(|writer| {
            let mut prepared = writer.prepare_commit()?;
            prepared.set_payload(&payload);
            let _ = prepared.commit()?;
            Ok(())
        })?;
        self.reader.reload()?;
        *self
            .committed
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = (seq, root);
        Ok(())
    }

    /// Every document's id and digest (`doc_digest`) as of the last commit: what a caller
    /// compares a state against to re-index only what differs from it.
    ///
    /// # Errors
    /// A tantivy failure, or a document without both.
    pub fn digests(&self) -> EyreResult<HashMap<[u8; 32], [u8; 32]>> {
        let searcher = self.reader.searcher();
        let mut out = HashMap::new();
        let (mut id, mut digest) = (Vec::new(), Vec::new());
        for segment in searcher.segment_readers() {
            let fast = segment.fast_fields();
            let ids = fast.bytes("_id")?.ok_or_else(|| eyre!("no _id column"))?;
            let digests = fast.bytes("_h")?.ok_or_else(|| eyre!("no _h column"))?;
            for doc in segment.doc_ids_alive() {
                let (Some(i), Some(h)) = (ids.term_ords(doc).next(), digests.term_ords(doc).next())
                else {
                    bail!("a document without its id or digest");
                };
                id.clear();
                digest.clear();
                let _ = ids.ord_to_bytes(i, &mut id)?;
                let _ = digests.ord_to_bytes(h, &mut digest)?;
                let (Ok(id), Ok(digest)) = (
                    <[u8; 32]>::try_from(&id[..]),
                    <[u8; 32]>::try_from(&digest[..]),
                ) else {
                    bail!("an id or digest that is not 32 bytes");
                };
                let _prev = out.insert(id, digest);
            }
        }
        Ok(out)
    }

    /// Documents in the index as of the last commit.
    #[must_use]
    pub fn num_docs(&self) -> u64 {
        self.reader.searcher().num_docs()
    }

    fn filter_query(&self, filter: &SearchFilter) -> EyreResult<Box<dyn Query>> {
        let field = |name: &str| {
            self.fields
                .by_name
                .get(name)
                .ok_or_else(|| eyre!("no field {name:?} in index {:?}", self.def.name))
        };
        let q: Box<dyn Query> = match filter {
            SearchFilter::Eq { field: name, value } => {
                let (kind, f, _) = field(name)?;
                if *kind != SearchFieldKind::Keyword {
                    bail!("{name:?} is not a keyword field");
                }
                Box::new(TermQuery::new(
                    Term::from_field_text(*f, value),
                    IndexRecordOption::Basic,
                ))
            }
            SearchFilter::Range {
                field: name,
                min,
                max,
            } => {
                let (kind, f, _) = field(name)?;
                if *kind != SearchFieldKind::U64 {
                    bail!("{name:?} is not a u64 field");
                }
                Box::new(RangeQuery::new(
                    Bound::Included(Term::from_field_u64(*f, *min)),
                    Bound::Included(Term::from_field_u64(*f, *max)),
                ))
            }
        };
        Ok(Box::new(ConstScoreQuery::new(q, 0.0)))
    }

    fn text_query(&self, req: &SearchRequest) -> EyreResult<Option<Box<dyn Query>>> {
        if req.mode == SearchMode::Substring {
            let chars = tokenize::trigram_text(&req.query);
            if chars.len() < 3 {
                bail!("a substring query needs at least 3 characters");
            }
            let grams: Vec<String> = chars.windows(3).map(|w| w.iter().collect()).collect();
            let mut per_field: Vec<(Occur, Box<dyn Query>)> = Vec::new();
            for f in &self.fields.text {
                let Some(tri) = f.tri else { continue };
                let q: Box<dyn Query> = if grams.len() == 1 {
                    Box::new(TermQuery::new(
                        Term::from_field_text(tri, &grams[0]),
                        IndexRecordOption::WithFreqs,
                    ))
                } else {
                    Box::new(PhraseQuery::new(
                        grams
                            .iter()
                            .map(|g| Term::from_field_text(tri, g))
                            .collect(),
                    ))
                };
                per_field.push((Occur::Should, Box::new(BoostQuery::new(q, f.boost))));
            }
            if per_field.is_empty() {
                bail!("index {:?} has no infix field", self.def.name);
            }
            return Ok(Some(Box::new(BooleanQuery::new(per_field))));
        }

        let mut terms: Vec<String> = tokenize::words(&req.query)
            .into_iter()
            .map(|t| t.text)
            .collect();
        if let SearchMode::Any { min_match } = req.mode {
            let mut seen = BTreeSet::new();
            terms.retain(|t| seen.insert(t.clone()));
            terms.truncate(MAX_ANY_WORDS);
            if terms.is_empty() {
                return Ok(None);
            }
            let any = terms
                .iter()
                .map(|text| (Occur::Should, self.word_query(text)))
                .collect();
            let least = usize::try_from(min_match)
                .unwrap_or(usize::MAX)
                .clamp(1, terms.len());
            return Ok(Some(Box::new(BooleanQuery::with_minimum_required_clauses(
                any, least,
            ))));
        }
        if terms.is_empty() {
            return Ok(None);
        }
        let last = terms.len() - 1;
        let mut must: Vec<(Occur, Box<dyn Query>)> = Vec::new();
        for (i, text) in terms.iter().enumerate() {
            let mut per_field: Vec<(Occur, Box<dyn Query>)> = Vec::new();
            for f in &self.fields.text {
                let term = Term::from_field_text(f.words, text);
                let q: Box<dyn Query> = match req.mode {
                    SearchMode::Prefix if i == last => {
                        Box::new(FuzzyTermQuery::new_prefix(term, 0, false))
                    }
                    SearchMode::Fuzzy => Box::new(FuzzyTermQuery::new(term, 1, true)),
                    _ => Box::new(TermQuery::new(term, IndexRecordOption::WithFreqs)),
                };
                per_field.push((Occur::Should, Box::new(BoostQuery::new(q, f.boost))));
            }
            must.push((Occur::Must, Box::new(BooleanQuery::new(per_field))));
        }
        Ok(Some(Box::new(BooleanQuery::new(must))))
    }

    /// `text` as a whole word in any text field, each field weighted by its boost.
    fn word_query(&self, text: &str) -> Box<dyn Query> {
        let per_field: Vec<(Occur, Box<dyn Query>)> = self
            .fields
            .text
            .iter()
            .map(|f| {
                let q: Box<dyn Query> = Box::new(TermQuery::new(
                    Term::from_field_text(f.words, text),
                    IndexRecordOption::WithFreqs,
                ));
                (
                    Occur::Should,
                    Box::new(BoostQuery::new(q, f.boost)) as Box<dyn Query>,
                )
            })
            .collect();
        Box::new(BooleanQuery::new(per_field))
    }

    /// The words a snippet marks, where they differ from what the query
    /// matched with: a prefix query's last word matches through an automaton,
    /// which names no word to mark, so it is spelled out as the words in the
    /// index it completes to. `None` marks what the query names.
    fn snippet_query(
        &self,
        searcher: &Searcher,
        req: &SearchRequest,
    ) -> EyreResult<Option<Box<dyn Query>>> {
        if req.mode != SearchMode::Prefix {
            return Ok(None);
        }
        let words: Vec<String> = tokenize::words(&req.query)
            .into_iter()
            .map(|t| t.text)
            .collect();
        let Some((last, done)) = words.split_last() else {
            return Ok(None);
        };
        let mut marked: Vec<(Occur, Box<dyn Query>)> = Vec::new();
        for f in &self.fields.text {
            let mut terms: Vec<Term> = done
                .iter()
                .map(|w| Term::from_field_text(f.words, w))
                .collect();
            terms.extend(completions(searcher, f.words, last)?);
            marked.extend(terms.into_iter().map(|t| {
                let q: Box<dyn Query> = Box::new(TermQuery::new(t, IndexRecordOption::Basic));
                (Occur::Should, q)
            }));
        }
        Ok(Some(Box::new(BooleanQuery::new(marked))))
    }

    /// The last commit, as a point-in-time view: later commits leave it as it is, and the
    /// segments it reads stay alive while it is held. [`ContextIndex::search_in`] queries it.
    #[must_use]
    pub fn searcher(&self) -> Searcher {
        self.reader.searcher()
    }

    /// Run `req` against the last commit.
    ///
    /// # Errors
    /// An invalid request (unknown field, oversized page) or a tantivy failure.
    pub fn search(&self, req: &SearchRequest) -> EyreResult<SearchResponse> {
        self.search_in(&self.reader.searcher(), req)
    }

    /// Run `req` against `searcher`, a commit of this index [`ContextIndex::searcher`]
    /// took, whatever was committed since.
    ///
    /// # Errors
    /// An invalid request (unknown field, oversized page) or a tantivy failure.
    pub fn search_in(
        &self,
        searcher: &Searcher,
        req: &SearchRequest,
    ) -> EyreResult<SearchResponse> {
        if req.query.len() > MAX_QUERY_LEN {
            bail!("query longer than {MAX_QUERY_LEN} bytes");
        }
        let limit = req.limit.clamp(1, MAX_LIMIT) as usize;
        let cursor = req.cursor.min(MAX_CURSOR) as usize;

        let text = self.text_query(req)?;
        let mut clauses: Vec<(Occur, Box<dyn Query>)> = Vec::new();
        if let Some(text) = &text {
            clauses.push((Occur::Must, text.box_clone()));
        }
        for filter in &req.filters {
            clauses.push((Occur::Must, self.filter_query(filter)?));
        }
        let query: Box<dyn Query> = if clauses.is_empty() {
            Box::new(AllQuery)
        } else {
            Box::new(BooleanQuery::new(clauses))
        };

        let page = TopDocs::with_limit(limit).and_offset(cursor);
        let (top, total): (Vec<(Score, DocAddress)>, usize) = match &req.order {
            SearchOrder::Relevance => searcher.search(&query, &(page.order_by_score(), Count))?,
            SearchOrder::Field { field, descending } => {
                match self.fields.by_name.get(field) {
                    Some((SearchFieldKind::U64, ..)) => {}
                    Some(_) => bail!("{field:?} is not a u64 field to order by"),
                    None => bail!("no field {field:?} in index {:?}", self.def.name),
                }
                let order = if *descending { Order::Desc } else { Order::Asc };
                let (top, total) =
                    searcher.search(&query, &(page.order_by_u64_field(field, order), Count))?;
                // An ordered page carries no relevance to report.
                (
                    top.into_iter().map(|(_, addr)| (0.0, addr)).collect(),
                    total,
                )
            }
        };

        // One generator per text field, in declaration order: a hit's snippet
        // comes from the first field its words were found in, so a document
        // matched in its body is not shown its title.
        let mut snippets = Vec::new();
        if let (Some(text), true) = (&text, self.opts.store_text) {
            if req.mode != SearchMode::Substring {
                let marked = self.snippet_query(searcher, req)?;
                let marked = marked.as_deref().unwrap_or(&**text);
                for field in &self.fields.text {
                    let mut g = SnippetGenerator::create(searcher, marked, field.words)?;
                    g.set_max_num_chars(120);
                    snippets.push(g);
                }
            }
        }

        let mut hits = Vec::with_capacity(top.len());
        for (score, addr) in top {
            let doc: TantivyDocument = searcher.doc(addr)?;
            let id: [u8; 32] = doc
                .get_first(self.fields.id)
                .and_then(|v| v.as_bytes())
                .and_then(|b| b.try_into().ok())
                .ok_or_else(|| eyre!("a document without an id"))?;
            let snippet = snippets
                .iter()
                .map(|g| g.snippet_from_doc(&doc))
                .find(|s| !s.highlighted().is_empty())
                .map(|s| s.to_html())
                .unwrap_or_default();
            hits.push(SearchHit { id, score, snippet });
        }
        let next = cursor + hits.len();
        Ok(SearchResponse {
            next_cursor: (hits.len() == limit && next < total)
                .then(|| u32::try_from(next).ok())
                .flatten(),
            total: total as u64,
            hits,
        })
    }
}

/// The words of `field` that start with `prefix`, across every segment, at
/// most [`MAX_SNIPPET_COMPLETIONS`] of them.
/// Wait for `writer`'s merges, then move `reader` onto the merged segments, so the
/// files of the ones they replaced can go.
fn close(writer: IndexWriter<TantivyDocument>, reader: &IndexReader) -> EyreResult<()> {
    writer.wait_merging_threads()?;
    reader.reload()?;
    Ok(())
}

impl Drop for ContextIndex {
    /// A released writer still closing holds the index's lock (a file, on disk):
    /// wait for it, so an index opened again over the same directory can write.
    fn drop(&mut self) {
        let _closed = self.finish_closing();
    }
}

fn completions(searcher: &Searcher, field: Field, prefix: &str) -> EyreResult<Vec<Term>> {
    let mut found = BTreeSet::new();
    for segment in searcher.segment_readers() {
        let index = segment.inverted_index(field)?;
        let mut stream = index.terms().range().ge(prefix.as_bytes()).into_stream()?;
        while found.len() < MAX_SNIPPET_COMPLETIONS && stream.advance() {
            let key = stream.key();
            if !key.starts_with(prefix.as_bytes()) {
                break;
            }
            if let Ok(word) = std::str::from_utf8(key) {
                let _new = found.insert(word.to_owned());
            }
        }
    }
    Ok(found
        .into_iter()
        .map(|w| Term::from_field_text(field, &w))
        .collect())
}
