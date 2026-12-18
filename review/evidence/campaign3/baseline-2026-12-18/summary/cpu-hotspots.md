# CPU hotspots (samply)
Sampled call stacks at 4 kHz while one pattern loops for 10 s (prepared statements). Each sample is weighted by the CPU time its thread used since the previous sample, so idle and blocked threads count only while they run; samples under the dataset `load` are dropped. `self` is CPU time in the function itself, `total` with everything it calls, both as a share of the pattern's CPU time. TrixDB frames are named from the build's PDB (`cpu/query_patterns.symbols.json`, written by `symbolize_cpu.py`); inlined callees are attributed to the function they were inlined into.

## file-oracle-insert_100_commit

4.13 s of CPU time.

**Self time**

| self | function |
|---|---|
| 12.9% | NtWaitForAlertByThreadId |
| 8.8% | ntdll.dll!fun_55ad0 |
| 6.5% | RtlFreeHeap |
| 3.5% | core::hash::sip::impl$5::write<core::hash::sip::Sip13Rounds> |
| 3.5% | vcruntime140.dll!fun_1e490 |
| 2.5% | redb::tree_store::btree_base::LeafMutator::update_key_end |
| 2.0% | vcruntime140.dll!fun_1c010 |
| 2.0% | redb::tree_store::btree_mutator::MutateHelper<ref$<slice2$<u8> >,ref$<slice2$<u8> > >::insert_helper<ref$<slice2$<u8> >,ref$<slice2$<u8> > > |
| 1.9% | core::hash::BuildHasher::hash_one<std::hash::random::RandomState,ref$<usize> > |
| 1.8% | core::hash::BuildHasher::hash_one<std::hash::random::RandomState,ref$<tuple$<u64,alloc::vec::Vec<u8,alloc::alloc::Global> > > > |
| 1.4% | redb::tree_store::page_store::cached_file::PagedCachedFile::write |
| 1.3% | trixdb_storage::txn::LockTable::release_all |
| 1.3% | redb::tree_store::page_store::cached_file::PagedCachedFile::read |
| 1.0% | redb::tree_store::btree_base::LeafMutator::update_value_end |
| 1.0% | ntdll.dll!fun_553e1 |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 51.8% | trixdb_storage::txn::run_commit_coordinator_with_shutdown |
| 44.5% | trixdb_storage::txn::CoordinatorState::process_batch_with_txns |
| 43.6% | trixdb_engine::session::Session::run_admitted |
| 39.3% | trixdb_engine::session::Session::execute_prepared |
| 36.2% | trixdb_engine::session::Session::run_compiled |
| 33.9% | trixdb_storage::single_file::impl$6::apply_batch |
| 33.9% | trixdb_storage::single_file::SingleFileRedbKv::apply_group |
| 25.1% | trixdb_engine::execution::StatementEnv::dispatch |
| 24.7% | trixdb_engine::dml::insert_tracked |
| 20.9% | redb::table::Table<ref$<slice2$<u8> >,ref$<slice2$<u8> > >::insert<ref$<slice2$<u8> >,ref$<slice2$<u8> >,ref$<slice2$<u8> >,ref$<slice2$<u8> > > |
| 19.6% | redb::tree_store::btree_mutator::MutateHelper<ref$<slice2$<u8> >,ref$<slice2$<u8> > >::insert_helper<ref$<slice2$<u8> >,ref$<slice2$<u8> > > |
| 12.7% | trixdb_engine::dml::TableWriter::insert |
| 12.7% | trixdb_engine::dml::insert_row_effects_parts |
| 12.5% | redb::transactions::WriteTransaction::commit |
| 11.1% | redb::transactions::WriteTransaction::durable_commit |
| 10.1% | redb::tree_store::page_store::page_manager::TransactionalMemory::commit |
| 8.8% | trixdb_rowstore::mutate::write_row_and_indexes_visible |
| 8.8% | trixdb_rowstore::mutate::write_row_and_indexes_impl |
| 7.6% | redb::tree_store::page_store::cached_file::PagedCachedFile::flush_write_buffer |
| 7.4% | redb::tree_store::page_store::file_backend::windows::impl$1::write |

## file-oracle-insert_commit

2.38 s of CPU time.

**Self time**

| self | function |
|---|---|
| 41.0% | NtWaitForAlertByThreadId |
| 3.5% | NtFlushBuffersFile |
| 2.7% | core::hash::sip::impl$5::write<core::hash::sip::Sip13Rounds> |
| 2.7% | RtlFreeHeap |
| 1.8% | redb::tree_store::btree_base::LeafMutator::update_key_end |
| 1.7% | ntdll.dll!fun_55ad0 |
| 1.6% | redb::tree_store::btree_mutator::MutateHelper<ref$<slice2$<u8> >,ref$<slice2$<u8> > >::insert_helper<ref$<slice2$<u8> >,ref$<slice2$<u8> > > |
| 1.6% | core::hash::BuildHasher::hash_one<std::hash::random::RandomState,ref$<tuple$<u64,alloc::vec::Vec<u8,alloc::alloc::Global> > > > |
| 1.5% | trixdb_storage::txn::LockTable::release_all |
| 1.2% | vcruntime140.dll!fun_1e490 |
| 1.2% | core::hash::BuildHasher::hash_one<std::hash::random::RandomState,ref$<usize> > |
| 1.0% | redb::tree_store::page_store::cached_file::PagedCachedFile::write |
| 0.9% | vcruntime140.dll!fun_1c010 |
| 0.9% | trixdb_storage::txn::CoordinatorState::process_batch_with_txns |
| 0.8% | RtlCopyMemory |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 69.2% | trixdb_storage::txn::run_commit_coordinator_with_shutdown |
| 48.7% | trixdb_storage::txn::CoordinatorState::process_batch_with_txns |
| 35.9% | trixdb_storage::single_file::impl$6::apply_batch |
| 35.8% | trixdb_storage::single_file::SingleFileRedbKv::apply_group |
| 29.8% | trixdb_engine::session::Session::run_admitted |
| 27.3% | trixdb_engine::session::Session::execute |
| 27.2% | trixdb_engine::session::Session::execute_statement |
| 27.0% | trixdb_engine::session::SessionCore::apply_txn_action |
| 27.0% | trixdb_engine::session::SessionCore::commit_outcome |
| 26.4% | trixdb_storage::txn::CommitWaiter::wait |
| 18.8% | redb::transactions::WriteTransaction::commit |
| 17.2% | redb::transactions::WriteTransaction::durable_commit |
| 16.6% | redb::table::Table<ref$<slice2$<u8> >,ref$<slice2$<u8> > >::insert<ref$<slice2$<u8> >,ref$<slice2$<u8> >,ref$<slice2$<u8> >,ref$<slice2$<u8> > > |
| 15.9% | redb::tree_store::page_store::page_manager::TransactionalMemory::commit |
| 15.5% | redb::tree_store::btree_mutator::MutateHelper<ref$<slice2$<u8> >,ref$<slice2$<u8> > >::insert_helper<ref$<slice2$<u8> >,ref$<slice2$<u8> > > |
| 7.6% | redb::tree_store::page_store::cached_file::PagedCachedFile::flush_write_buffer |
| 7.2% | redb::tree_store::page_store::file_backend::windows::impl$1::write |
| 3.9% | trixdb_storage::txn::LockTable::release_all |
| 3.8% | redb::tree_store::btree_base::LeafMutator::insert |
| 3.1% | redb::tree_store::page_store::cached_file::PagedCachedFile::write |

## memory-mysql-exists_correlated

9.95 s of CPU time.

**Self time**

| self | function |
|---|---|
| 14.0% | vcruntime140.dll!fun_1e490 |
| 11.8% | ntdll.dll!fun_55ad0 |
| 11.7% | trixdb_storage::memory_tree::Tree::get |
| 7.9% | RtlFreeHeap |
| 4.6% | trixdb_ir::expr::arena::ExprRef::eval_ctx |
| 4.1% | trixdb_storage::key_codec::decode_row_projected_reuse |
| 3.1% | trixdb_storage::key_codec::decode_row_v2_complement_into |
| 2.9% | ntdll.dll!fun_553e1 |
| 1.9% | query_patterns::run_pattern::closure$1 |
| 1.7% | RtlAllocateHeap |
| 1.7% | ntdll.dll!fun_5a5c0 |
| 1.4% | trixdb_executor::scan::LazyScan::refill_index_probe |
| 1.3% | trixdb_ir::expr::arena::ExprRef::node |
| 1.3% | trixdb_rowstore::keyutil::index_key_pk_suffix_slice |
| 1.2% | trixdb_executor::scan::LazyScan::buffer_row_slice |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 82.8% | trixdb_engine::cursor::QueryCursor::next_row |
| 82.7% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExec> |
| 80.7% | trixdb_executor::operators::filter::impl$4::next_into |
| 80.5% | trixdb_executor::scan::impl$5::next_into |
| 80.4% | trixdb_executor::scan::LazyScan::next_row_into |
| 79.8% | trixdb_executor::scan::LazyScan::refill_index_probe |
| 52.1% | trixdb_storage::txn::FrozenReadView::get_with |
| 51.0% | trixdb_storage::txn::merged_get_with |
| 50.9% | trixdb_storage::kv::impl$3::get_with |
| 25.4% | trixdb_storage::memory_tree::Tree::get |
| 24.4% | trixdb_executor::scan::LazyScan::buffer_row_slice |
| 23.1% | trixdb_executor::scan::decode_accepted |
| 8.3% | trixdb_executor::scan::ScanFilter::accepts_row |
| 8.3% | trixdb_storage::txn::FrozenReadView::scan_visit |
| 8.3% | trixdb_storage::txn::merged_scan_visit |
| 8.3% | trixdb_storage::kv::impl$3::visit |
| 7.9% | trixdb_ir::expr::arena::BoundExpr::eval |
| 7.7% | trixdb_storage::key_codec::decode_row_v2_complement_into |
| 7.7% | trixdb_ir::expr::arena::ExprRef::eval_ctx |
| 7.6% | trixdb_rowstore::keyutil::row_key_for_pk_suffix |

## memory-mysql-group_by_status

9.98 s of CPU time.

**Self time**

| self | function |
|---|---|
| 17.8% | ntdll.dll!fun_55ad0 |
| 12.5% | RtlFreeHeap |
| 6.7% | trixdb_storage::key_codec::decode_row_projected_into |
| 5.9% | trixdb_core::collation::Uca::character |
| 3.9% | trixdb_executor::volcano::agg::AggState<trixdb_ir::expr::arena::BoundExpr>::update<trixdb_ir::expr::arena::BoundExpr> |
| 3.7% | trixdb_executor::volcano::agg::impl$0::initialize::closure$5<trixdb_ir::expr::arena::BoundExpr> |
| 3.6% | RtlAllocateHeap |
| 3.3% | trixdb_storage::key_codec::decode_v2_column |
| 3.2% | core::hash::BuildHasher::hash_one<std::hash::random::RandomState,ref$<u32> > |
| 2.2% | GetProcessHeap |
| 2.2% | trixdb_rowstore::encode::decode_scanned_row_into |
| 2.0% | alloc::raw_vec::RawVecInner<alloc::alloc::Global>::finish_grow<alloc::alloc::Global> |
| 1.9% | ntdll.dll!fun_553e1 |
| 1.8% | vcruntime140.dll!fun_1e490 |
| 1.7% | trixdb_core::numeric::opaque_key_hash |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 99.5% | trixdb_engine::cursor::QueryCursor::next_row |
| 99.5% | trixdb_executor::operators::sort::impl$7::next_into |
| 99.5% | trixdb_executor::operators::filter::impl$4::next_into |
| 99.5% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExec> |
| 99.4% | trixdb_executor::volcano::agg::impl$2::next_into<trixdb_ir::expr::arena::BoundExpr> |
| 99.4% | trixdb_executor::volcano::agg::HashAggregateExec<trixdb_ir::expr::arena::BoundExpr>::initialize<trixdb_ir::expr::arena::BoundExpr> |
| 99.4% | trixdb_executor::scan::LazyScan::scan_each |
| 99.4% | trixdb_executor::scan::impl$5::drain |
| 99.4% | trixdb_storage::txn::FrozenReadView::scan_visit |
| 99.4% | trixdb_storage::txn::merged_scan_visit |
| 99.4% | trixdb_storage::kv::impl$3::visit |
| 75.4% | trixdb_executor::volcano::agg::impl$0::initialize::closure$5<trixdb_ir::expr::arena::BoundExpr> |
| 43.2% | trixdb_core::collation::CollationId::group_key |
| 43.1% | trixdb_core::collation::Collation::key |
| 31.1% | trixdb_core::collation::Uca::text |
| 30.8% | trixdb_core::collation::Uca::character |
| 20.5% | trixdb_executor::scan::decode_accepted |
| 19.9% | trixdb_rowstore::encode::decode_scanned_row_into |
| 17.8% | trixdb_storage::key_codec::decode_row_projected_into |
| 11.4% | trixdb_executor::volcano::agg::AggState<trixdb_ir::expr::arena::BoundExpr>::update<trixdb_ir::expr::arena::BoundExpr> |

## memory-mysql-in_list_10

9.97 s of CPU time.

**Self time**

| self | function |
|---|---|
| 67.6% | trixdb_ir::expr::arena::ExprRef::eval_ctx |
| 6.6% | trixdb_storage::key_codec::decode_v2_column |
| 4.5% | trixdb_ir::expr::arena::ExprRef::node |
| 4.0% | trixdb_storage::kv::impl$3::visit |
| 3.1% | trixdb_storage::key_codec::decode_row_projected_reuse |
| 2.3% | trixdb_executor::scan::impl$2::refill_rows::closure$0 |
| 1.7% | trixdb_ir::expr::arena::ExprRef::eval_ref_ctx |
| 1.7% | trixdb_storage::key_codec::PostcardValueCursor::value |
| 1.4% | trixdb_storage::memory_tree::impl$4::next |
| 1.4% | trixdb_ir::expr::coerce::column_domain |
| 1.2% | trixdb_executor::scan::decode_accepted |
| 0.7% | trixdb_storage::key_codec::V2RowView::parse |
| 0.4% | ntdll.dll!fun_55ad0 |
| 0.4% | trixdb_storage::key_codec::PostcardValueCursor::varint_u64 |
| 0.4% | trixdb_storage::key_codec::V2RowView::col_slice |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 97.6% | trixdb_engine::cursor::QueryCursor::next_row |
| 97.6% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExec> |
| 97.6% | trixdb_executor::operators::filter::impl$4::next_into |
| 97.6% | trixdb_executor::scan::impl$5::next_into |
| 97.5% | trixdb_executor::scan::LazyScan::next_row_into |
| 97.5% | trixdb_executor::scan::LazyScan::refill_rows |
| 97.5% | trixdb_storage::txn::FrozenReadView::scan_visit |
| 97.5% | trixdb_storage::txn::merged_scan_visit |
| 97.5% | trixdb_storage::kv::impl$3::visit |
| 92.0% | trixdb_executor::scan::impl$2::refill_rows::closure$0 |
| 89.6% | trixdb_executor::scan::decode_accepted |
| 75.5% | trixdb_executor::scan::ScanFilter::accepts_row |
| 75.4% | trixdb_ir::expr::arena::BoundExpr::eval |
| 75.4% | trixdb_ir::expr::arena::ExprRef::eval_ctx |
| 12.9% | trixdb_storage::key_codec::decode_row_projected_reuse |
| 8.6% | trixdb_storage::key_codec::decode_v2_column |
| 5.4% | trixdb_ir::expr::arena::ExprRef::eval_ref_ctx |
| 4.5% | trixdb_ir::expr::arena::ExprRef::node |
| 2.1% | trixdb_storage::key_codec::PostcardValueCursor::value |
| 1.9% | trixdb_engine::session::Session::execute_prepared |

## memory-mysql-insert_100_commit

3.41 s of CPU time.

**Self time**

| self | function |
|---|---|
| 24.5% | ntdll.dll!fun_55ad0 |
| 14.2% | RtlFreeHeap |
| 5.5% | vcruntime140.dll!fun_1e490 |
| 2.9% | vcruntime140.dll!fun_1c010 |
| 2.5% | ntdll.dll!fun_553e1 |
| 2.2% | RtlAllocateHeap |
| 1.9% | core::hash::BuildHasher::hash_one<std::hash::random::RandomState,ref$<tuple$<u64,alloc::vec::Vec<u8,alloc::alloc::Global> > > > |
| 1.9% | core::hash::sip::impl$5::write<core::hash::sip::Sip13Rounds> |
| 1.8% | trixdb_storage::memory_tree::insert_recursive |
| 1.7% | alloc::collections::btree::map::impl$0::drop<u64,alloc::collections::btree::map::BTreeMap<alloc::vec::Vec<u8,alloc::alloc::Global>,enum2$<trixdb_storage::kv::Wr |
| 1.6% | alloc::collections::btree::map::impl$2::clone::clone_subtree<alloc::vec::Vec<u8,alloc::alloc::Global>,enum2$<trixdb_storage::kv::WriteOp>,alloc::alloc::Global> |
| 1.6% | GetProcessHeap |
| 1.2% | ntdll.dll!fun_5559e |
| 1.0% | std::sys::alloc::windows::process_heap_alloc |
| 1.0% | g07::alloc::impl$1::dealloc |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 92.6% | trixdb_engine::session::Session::run_admitted |
| 82.3% | trixdb_engine::session::Session::execute_prepared |
| 78.1% | trixdb_engine::session::Session::run_compiled |
| 63.6% | trixdb_engine::execution::StatementEnv::dispatch |
| 49.4% | trixdb_engine::dml::insert_tracked |
| 33.6% | trixdb_engine::dml::TableWriter::insert |
| 33.6% | trixdb_engine::dml::insert_row_effects_parts |
| 29.4% | trixdb_rowstore::mutate::write_row_and_indexes_visible |
| 29.3% | trixdb_rowstore::mutate::write_row_and_indexes_impl |
| 25.3% | trixdb_storage::txn::Transaction::put |
| 14.0% | trixdb_engine::session::Session::execute |
| 13.9% | trixdb_engine::session::Session::execute_statement |
| 13.8% | trixdb_engine::session::SessionCore::apply_txn_action |
| 13.8% | trixdb_engine::session::SessionCore::commit_outcome |
| 13.7% | trixdb_storage::txn::Transaction::submit_commit |
| 13.4% | trixdb_storage::txn::CoordinatorState::process_batch_with_txns |
| 10.9% | trixdb_engine::triggers::StatementFunctionService::finish |
| 10.8% | trixdb_storage::txn::Transaction::merge_branch |
| 6.0% | trixdb_storage::txn::Transaction::lock_key |
| 5.9% | trixdb_storage::kv::impl$4::apply_batch |

## memory-mysql-insert_commit

9.99 s of CPU time.

**Self time**

| self | function |
|---|---|
| 18.9% | ntdll.dll!fun_55ad0 |
| 11.3% | RtlFreeHeap |
| 3.6% | vcruntime140.dll!fun_1e490 |
| 2.3% | core::hash::sip::impl$5::write<core::hash::sip::Sip13Rounds> |
| 2.1% | trixdb_storage::memory_tree::insert_recursive |
| 2.1% | vcruntime140.dll!fun_1c010 |
| 2.1% | RtlAllocateHeap |
| 1.9% | trixdb_engine::rights::FunctionOutput::clear_origin |
| 1.9% | core::hash::BuildHasher::hash_one<std::hash::random::RandomState,ref$<tuple$<u64,alloc::vec::Vec<u8,alloc::alloc::Global> > > > |
| 1.6% | ntdll.dll!fun_553e1 |
| 1.4% | trixdb_engine::session::Session::run_compiled |
| 1.3% | GetProcessHeap |
| 1.2% | trixdb_storage::txn::CoordinatorState::process_batch_with_txns |
| 1.0% | RtlQueryPerformanceCounter |
| 0.9% | ntdll.dll!fun_5559e |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 90.0% | trixdb_engine::session::Session::run_admitted |
| 74.0% | trixdb_engine::session::Session::execute_prepared |
| 66.2% | trixdb_engine::session::Session::run_compiled |
| 44.7% | trixdb_engine::execution::StatementEnv::dispatch |
| 25.0% | trixdb_engine::session::Session::execute |
| 23.2% | trixdb_engine::session::Session::execute_statement |
| 21.6% | trixdb_engine::session::SessionCore::apply_txn_action |
| 21.4% | trixdb_engine::session::SessionCore::commit_outcome |
| 19.4% | trixdb_storage::txn::Transaction::submit_commit |
| 19.3% | trixdb_engine::dml::insert_tracked |
| 19.2% | trixdb_engine::dml::delete_tracked |
| 17.1% | trixdb_storage::txn::CoordinatorState::process_batch_with_txns |
| 6.5% | trixdb_compiler_port::frame::Frame::expr |
| 5.9% | trixdb_storage::txn::LockTable::acquire_impl |
| 5.8% | trixdb_engine::dml::TableWriter::insert |
| 5.8% | trixdb_engine::dml::insert_row_effects_parts |
| 5.8% | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > |
| 5.6% | trixdb_storage::txn::Transaction::lock_key |
| 4.9% | trixdb_storage::kv::impl$4::apply_batch |
| 4.5% | trixdb_engine::dml::TableWriter::delete |

## memory-mysql-join_group_region

9.99 s of CPU time.

**Self time**

| self | function |
|---|---|
| 13.6% | ntdll.dll!fun_55ad0 |
| 13.2% | trixdb_storage::memory_tree::Tree::get |
| 13.0% | vcruntime140.dll!fun_1e490 |
| 8.6% | RtlFreeHeap |
| 3.3% | trixdb_storage::key_codec::decode_row_projected_into |
| 2.3% | core::iter::adapters::cloned::impl$1::fold<core::slice::iter::Iter<enum2$<trixdb_core::types::Value> >,enum2$<trixdb_core::types::Value>,tuple$<>,core::iter::tr |
| 2.3% | ntdll.dll!fun_553e1 |
| 2.1% | RtlAllocateHeap |
| 2.0% | core::iter::adapters::map::impl$2::try_fold<enum2$<core::result::Result<enum2$<trixdb_core::types::Value>,enum2$<trixdb_core::error::DbError> > >,core::iter::ad |
| 1.9% | trixdb_core::collation::Uca::character |
| 1.7% | core::iter::adapters::map::impl$2::fold<enum2$<trixdb_core::types::Value>,core::slice::iter::Iter<usize>,trixdb_executor::statistics::gather::closure$1::closure |
| 1.6% | trixdb_storage::memory_tree::Tree::scan |
| 1.3% | trixdb_executor::volcano::agg::impl$0::initialize::closure$5<trixdb_ir::expr::arena::BoundExpr> |
| 1.2% | enum2$<trixdb_core::domain::Domain>::eq_grouped |
| 1.2% | trixdb_storage::key_codec::decode_v2_column |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 99.6% | trixdb_executor::operators::sort::impl$7::next_into |
| 99.6% | trixdb_executor::operators::filter::impl$4::next_into |
| 99.6% | trixdb_engine::cursor::QueryCursor::next_row |
| 99.6% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExec> |
| 99.6% | trixdb_executor::volcano::agg::HashAggregateExec<trixdb_ir::expr::arena::BoundExpr>::initialize<trixdb_ir::expr::arena::BoundExpr> |
| 99.6% | trixdb_executor::volcano::agg::impl$2::next_into<trixdb_ir::expr::arena::BoundExpr> |
| 99.6% | trixdb_executor::volcano::runtime::Executor::drain<trixdb_executor::volcano::join::IndexedNestedLoopExec<trixdb_ir::expr::arena::BoundExpr> > |
| 74.6% | trixdb_executor::volcano::join::impl$5::next_into<trixdb_ir::expr::arena::BoundExpr> |
| 53.0% | trixdb_executor::inl::impl$0::next_row |
| 52.2% | trixdb_executor::scan::LazyScan::next_row |
| 51.3% | trixdb_executor::scan::LazyScan::refill_index_probe |
| 33.8% | trixdb_storage::txn::FrozenReadView::get_with |
| 33.4% | trixdb_storage::txn::merged_get_with |
| 33.3% | trixdb_storage::kv::impl$3::get_with |
| 24.9% | trixdb_executor::volcano::agg::impl$0::initialize::closure$5<trixdb_ir::expr::arena::BoundExpr> |
| 24.3% | trixdb_storage::memory_tree::Tree::get |
| 14.5% | trixdb_core::collation::CollationId::group_key |
| 14.4% | trixdb_core::collation::Collation::key |
| 10.8% | trixdb_core::collation::Uca::text |
| 10.6% | trixdb_core::collation::Uca::character |

## memory-mysql-left_join_3

9.99 s of CPU time.

**Self time**

| self | function |
|---|---|
| 16.1% | trixdb_storage::key_codec::decode_v2_column |
| 12.1% | trixdb_storage::key_codec::decode_row_projected_into |
| 7.8% | ntdll.dll!fun_55ad0 |
| 5.3% | trixdb_executor::scan::impl$2::refill_rows::closure$0 |
| 5.1% | trixdb_executor::scan::LazyScan::next_row_into |
| 5.0% | core::ptr::drop_glue<trixdb_executor::volcano::join::HashJoinExec<trixdb_ir::expr::arena::BoundExpr> > |
| 4.5% | RtlFreeHeap |
| 4.3% | trixdb_storage::kv::impl$3::visit |
| 3.6% | trixdb_executor::volcano::join::HashJoinExec<trixdb_ir::expr::arena::BoundExpr>::initialize_right<trixdb_ir::expr::arena::BoundExpr> |
| 3.0% | trixdb_storage::key_codec::V2RowView::parse |
| 2.9% | trixdb_rowstore::encode::decode_scanned_row_into |
| 2.8% | trixdb_storage::key_codec::V2RowView::col_slice |
| 2.6% | ntdll.dll!fun_d1551 |
| 2.3% | trixdb_storage::key_codec::PostcardValueCursor::value |
| 2.2% | trixdb_executor::scan::decode_accepted |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 86.1% | trixdb_engine::cursor::QueryCursor::next_row |
| 86.1% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExec> |
| 86.1% | trixdb_executor::volcano::join::impl$14::next_into<trixdb_ir::expr::arena::BoundExpr> |
| 86.1% | trixdb_executor::operators::filter::impl$4::next_into |
| 84.0% | trixdb_executor::volcano::join::HashJoinExec<trixdb_ir::expr::arena::BoundExpr>::initialize_right<trixdb_ir::expr::arena::BoundExpr> |
| 77.4% | trixdb_executor::scan::impl$5::next_into |
| 77.3% | trixdb_executor::scan::LazyScan::next_row_into |
| 72.2% | trixdb_executor::scan::LazyScan::refill_rows |
| 71.9% | trixdb_storage::txn::FrozenReadView::scan_visit |
| 71.9% | trixdb_storage::txn::merged_scan_visit |
| 71.8% | trixdb_storage::kv::impl$3::visit |
| 64.5% | trixdb_executor::scan::impl$2::refill_rows::closure$0 |
| 59.1% | trixdb_executor::scan::decode_accepted |
| 56.3% | trixdb_rowstore::encode::decode_scanned_row_into |
| 53.4% | trixdb_storage::key_codec::decode_row_projected_into |
| 19.5% | trixdb_storage::key_codec::decode_v2_column |
| 3.4% | trixdb_storage::key_codec::PostcardValueCursor::value |
| 3.0% | trixdb_storage::key_codec::V2RowView::parse |
| 2.8% | trixdb_storage::key_codec::V2RowView::col_slice |
| 2.0% | trixdb_storage::memory_tree::impl$4::next |

## memory-mysql-lob_read_100k

9.96 s of CPU time.

**Self time**

| self | function |
|---|---|
| 45.8% | query_patterns::run_pattern::closure$1 |
| 24.5% | core::fmt::impl$19::fmt |
| 12.2% | vcruntime140.dll!fun_1bc50 |
| 2.3% | ntdll.dll!fun_55ad0 |
| 1.8% | core::str::converts::from_utf8 |
| 1.4% | RtlFreeHeap |
| 1.0% | RtlCopyMemory |
| 0.9% | ntdll.dll!fun_7210 |
| 0.8% | ntdll.dll!fun_a7ac |
| 0.5% | vcruntime140.dll!fun_1c010 |
| 0.5% | ntdll.dll!fun_8640 |
| 0.3% | ntdll.dll!fun_553e1 |
| 0.2% | vcruntime140.dll!fun_1e490 |
| 0.2% | RtlAllocateHeap |
| 0.2% | GetProcessHeap |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 10.3% | trixdb_engine::session::Session::execute_prepared |
| 9.8% | trixdb_engine::session::Session::run_admitted |
| 9.8% | trixdb_engine::session::Session::run_compiled |
| 8.0% | trixdb_engine::execution::StatementEnv::dispatch |
| 7.9% | trixdb_sql::query::impl$1::open |
| 7.8% | trixdb_sql::frontend_compiler::plan_query_with_column_usage |
| 4.7% | trixdb_sql::frontend_compiler::bind::bind_query |
| 4.7% | trixdb_sql::frontend_compiler::bind::bind_query_typed |
| 4.2% | trixdb_engine::cursor::QueryCursor::next_row |
| 4.2% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExec> |
| 4.1% | trixdb_executor::operators::filter::impl$4::next_into |
| 4.1% | trixdb_executor::scan::impl$5::next_into |
| 4.1% | trixdb_executor::scan::LazyScan::next_row_into |
| 4.1% | trixdb_executor::scan::LazyScan::begin_partition |
| 4.0% | trixdb_storage::txn::FrozenReadView::get_with |
| 4.0% | trixdb_storage::txn::merged_get_with |
| 4.0% | trixdb_storage::kv::impl$3::get_with |
| 3.8% | trixdb_executor::scan::LazyScan::buffer_row_slice |
| 3.7% | trixdb_sql::frontend_compiler::bind::bind_select |
| 3.7% | trixdb_executor::scan::decode_accepted |

## memory-mysql-lob_write_100k

9.98 s of CPU time.

**Self time**

| self | function |
|---|---|
| 53.8% | trixdb_core::collation::charset::CharsetId::contains |
| 25.9% | trixdb_ir::mysql::store::assign |
| 7.2% | vcruntime140.dll!fun_1bc50 |
| 2.3% | ntdll.dll!fun_7210 |
| 1.0% | core::str::converts::from_utf8 |
| 1.0% | core::str::count::do_count_chars |
| 0.9% | ntdll.dll!fun_a7ac |
| 0.9% | ntdll.dll!fun_55ad0 |
| 0.7% | RtlFreeHeap |
| 0.4% | trixdb_core::collation::charset::CharsetId::byte_len |
| 0.3% | ntdll.dll!fun_8640 |
| 0.3% | vcruntime140.dll!fun_1e490 |
| 0.2% | ntoskrnl.exe!fun_6c8dc0 |
| 0.1% | vcruntime140.dll!fun_1c010 |
| 0.1% | RtlAllocateHeap |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 98.4% | trixdb_engine::session::Session::run_admitted |
| 96.1% | trixdb_engine::session::Session::execute_prepared |
| 95.8% | trixdb_engine::session::Session::run_compiled |
| 94.9% | trixdb_engine::execution::StatementEnv::dispatch |
| 94.6% | trixdb_engine::dml::update_tracked |
| 82.4% | trixdb_rowstore::values::coerce_column |
| 82.4% | trixdb_ir::mysql::store::assign |
| 53.9% | trixdb_core::collation::charset::CharsetId::contains |
| 4.0% | trixdb_core::types::impl$37::clone |
| 2.8% | trixdb_engine::session::Session::execute |
| 2.6% | trixdb_engine::session::Session::execute_statement |
| 2.5% | trixdb_engine::session::SessionCore::apply_txn_action |
| 2.5% | trixdb_engine::session::SessionCore::commit_outcome |
| 2.4% | trixdb_executor::scan::scan_table_rows |
| 2.3% | trixdb_storage::txn::FrozenReadView::get_with |
| 2.3% | trixdb_storage::kv::impl$3::get_with |
| 2.3% | trixdb_storage::txn::merged_get_with |
| 2.2% | trixdb_storage::txn::Transaction::submit_commit |
| 2.2% | trixdb_storage::key_codec::decode_row |
| 2.2% | trixdb_rowstore::encode::decode_scanned_row |

## memory-mysql-pk_point

9.95 s of CPU time.

**Self time**

| self | function |
|---|---|
| 19.6% | ntdll.dll!fun_55ad0 |
| 12.4% | RtlFreeHeap |
| 6.7% | ntdll.dll!fun_d1551 |
| 4.0% | vcruntime140.dll!fun_1c010 |
| 2.5% | RtlAllocateHeap |
| 1.9% | vcruntime140.dll!fun_1e490 |
| 1.9% | ntdll.dll!fun_553e1 |
| 1.8% | trixdb_storage::memory_tree::Tree::get |
| 1.7% | psm::stack_pointer |
| 1.5% | trixdb_ir::expr::arena::ExprRef::node |
| 1.4% | GetProcessHeap |
| 1.3% | alloc::vec::impl$12::clone<trixdb_core::types::ColumnMeta,alloc::alloc::Global> |
| 1.1% | alloc::string::impl$6::clone |
| 1.0% | ntdll.dll!fun_5559e |
| 0.9% | std::sys::alloc::windows::process_heap_alloc |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 89.1% | trixdb_engine::session::Session::execute_prepared |
| 86.4% | trixdb_engine::session::Session::run_admitted |
| 86.1% | trixdb_engine::session::Session::run_compiled |
| 75.9% | trixdb_engine::execution::StatementEnv::dispatch |
| 75.1% | trixdb_sql::query::impl$1::open |
| 74.6% | trixdb_sql::frontend_compiler::plan_query_with_column_usage |
| 48.9% | trixdb_sql::frontend_compiler::bind::bind_query |
| 48.7% | trixdb_sql::frontend_compiler::bind::bind_query_typed |
| 41.4% | trixdb_sql::frontend_compiler::bind::bind_select |
| 19.2% | trixdb_sql::frontend_compiler::bind::bind_table_with_joins |
| 19.2% | trixdb_frontend_support::expr_bind::impl$1::bind |
| 19.2% | trixdb_frontend_support::expr_bind::Binder::bind_node |
| 18.7% | trixdb_sql::frontend_compiler::bind::bind_table_factor |
| 12.9% | trixdb_frontend_support::expr_bind::Binder::bind_identifier |
| 11.9% | trixdb_sql::frontend_compiler::bind::expand_projection |
| 8.3% | trixdb_sql::frontend_compiler::bind::bind_preserving |
| 8.0% | trixdb_dialect_mysql::expression::expression<dyn$<trixdb_frontend_support::lower::LowerHost> > |
| 8.0% | trixdb_dialect_mysql::expression::Binder<dyn$<trixdb_frontend_support::lower::LowerHost> >::lower<dyn$<trixdb_frontend_support::lower::LowerHost> > |
| 7.9% | trixdb_dialect_mysql::expression::Binder<dyn$<trixdb_frontend_support::lower::LowerHost> >::compare<dyn$<trixdb_frontend_support::lower::LowerHost> > |
| 7.7% | trixdb_ir::scope::Scope::resolve |

## memory-mysql-pk_range_100

9.58 s of CPU time.

**Self time**

| self | function |
|---|---|
| 14.4% | ntdll.dll!fun_55ad0 |
| 10.7% | RtlFreeHeap |
| 4.5% | trixdb_executor::operators::filter::impl$4::next_into |
| 4.0% | trixdb_storage::key_codec::decode_v2_column |
| 3.8% | trixdb_executor::scan::decode_accepted |
| 3.5% | query_patterns::run_pattern::closure$1 |
| 2.6% | RtlAllocateHeap |
| 2.4% | trixdb_storage::key_codec::V2RowView::parse |
| 2.1% | ntdll.dll!fun_553e1 |
| 1.8% | vcruntime140.dll!fun_1c010 |
| 1.7% | alloc::raw_vec::impl$4::reserve::do_reserve_and_handle<alloc::alloc::Global> |
| 1.6% | alloc::raw_vec::RawVecInner::finish_grow<alloc::alloc::Global> |
| 1.6% | trixdb_storage::key_codec::V2RowView::col_slice |
| 1.5% | core::fmt::num::imp::impl$17::_fmt_inner |
| 1.5% | vcruntime140.dll!fun_1e490 |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 32.9% | trixdb_engine::cursor::QueryCursor::next_row |
| 32.7% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExec> |
| 31.8% | trixdb_engine::session::Session::execute_prepared |
| 30.8% | trixdb_engine::session::Session::run_admitted |
| 30.7% | trixdb_engine::session::Session::run_compiled |
| 30.6% | trixdb_executor::operators::filter::impl$4::next_into |
| 26.9% | trixdb_engine::execution::StatementEnv::dispatch |
| 26.7% | trixdb_sql::query::impl$1::open |
| 26.5% | trixdb_sql::frontend_compiler::plan_query_with_column_usage |
| 25.0% | trixdb_executor::scan::impl$5::next_into |
| 24.9% | trixdb_executor::scan::LazyScan::next_row_into |
| 23.4% | trixdb_executor::scan::LazyScan::refill_rows |
| 23.0% | trixdb_storage::txn::FrozenReadView::scan_visit |
| 22.9% | trixdb_storage::txn::merged_scan_visit |
| 22.9% | trixdb_storage::kv::impl$3::visit |
| 18.6% | trixdb_executor::scan::impl$2::refill_rows::closure$0 |
| 16.8% | trixdb_executor::scan::decode_accepted |
| 16.2% | trixdb_sql::frontend_compiler::bind::bind_query |
| 16.2% | trixdb_sql::frontend_compiler::bind::bind_query_typed |
| 12.5% | trixdb_sql::frontend_compiler::bind::bind_select |

## memory-mysql-scalar_subquery

9.97 s of CPU time.

**Self time**

| self | function |
|---|---|
| 32.7% | trixdb_executor::scan::decode_accepted |
| 20.1% | trixdb_storage::kv::impl$3::visit |
| 19.0% | trixdb_storage::key_codec::V2RowView::parse |
| 15.5% | trixdb_storage::memory_tree::impl$4::next |
| 3.0% | trixdb_storage::key_codec::V2RowView::col_slice |
| 2.9% | core::ops::function::FnOnce::call_once<trixdb_executor::scan::impl$2::scan_each_inner::closure_env$1,tuple$<ref$<slice2$<u8> >,ref$<slice2$<u8> > > > |
| 2.0% | vcruntime140.dll!fun_1e490 |
| 1.9% | trixdb_storage::key_codec::RawV2Row::read_zigzag_tag |
| 0.6% | trixdb_storage::key_codec::PostcardValueCursor::varint_u64 |
| 0.6% | trixdb_storage::key_codec::PostcardValueCursor::zigzag_i64 |
| 0.2% | RtlFreeHeap |
| 0.2% | ntdll.dll!fun_55ad0 |
| 0.1% | alloc::vec::impl$26::drop<tuple$<alloc::sync::Arc<slice2$<u8>,alloc::alloc::Global>,alloc::sync::Arc<slice2$<u8>,alloc::alloc::Global> >,alloc::alloc::Global> |
| 0.1% | vcruntime140.dll!fun_1c010 |
| 0.0% | trixdb_ir::expr::arena::ExprRef::node |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 99.2% | trixdb_engine::cursor::QueryCursor::next_row |
| 99.2% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExec> |
| 99.2% | trixdb_executor::operators::filter::impl$4::next_into |
| 99.2% | trixdb_ir::expr::arena::BoundExpr::eval |
| 99.2% | trixdb_ir::expr::arena::ExprRef::eval_ctx |
| 99.2% | trixdb_executor::operators::filter::impl$6::eval_slot |
| 99.2% | trixdb_sql::subquery_runner::impl$2::scalar |
| 98.7% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::volcano::agg::HashAggregateExec<trixdb_ir::expr::arena::BoundExpr> > |
| 98.7% | trixdb_executor::volcano::agg::impl$2::next_into<trixdb_ir::expr::arena::BoundExpr> |
| 98.7% | trixdb_executor::volcano::agg::HashAggregateExec<trixdb_ir::expr::arena::BoundExpr>::initialize<trixdb_ir::expr::arena::BoundExpr> |
| 98.5% | trixdb_executor::scan::impl$5::drain |
| 98.5% | trixdb_executor::scan::LazyScan::scan_each |
| 98.5% | trixdb_storage::txn::FrozenReadView::scan_visit |
| 98.5% | trixdb_storage::txn::merged_scan_visit |
| 98.5% | trixdb_storage::kv::impl$3::visit |
| 57.8% | trixdb_executor::scan::decode_accepted |
| 19.0% | trixdb_storage::key_codec::V2RowView::parse |
| 17.6% | trixdb_storage::memory_tree::impl$4::next |
| 6.1% | trixdb_storage::key_codec::RawV2Row::read_zigzag_tag |
| 3.0% | trixdb_storage::key_codec::V2RowView::col_slice |

## memory-mysql-scan_filter

9.97 s of CPU time.

**Self time**

| self | function |
|---|---|
| 37.1% | trixdb_executor::scan::decode_accepted |
| 13.6% | trixdb_storage::kv::impl$3::visit |
| 11.5% | trixdb_storage::key_codec::V2RowView::parse |
| 9.9% | trixdb_storage::memory_tree::impl$4::next |
| 4.2% | core::ops::function::FnOnce::call_once<trixdb_executor::scan::impl$2::scan_each_inner::closure_env$1,tuple$<ref$<slice2$<u8> >,ref$<slice2$<u8> > > > |
| 3.2% | trixdb_storage::key_codec::RawV2Row::decode_into |
| 3.0% | vcruntime140.dll!fun_1e490 |
| 2.5% | trixdb_storage::key_codec::V2RowView::col_slice |
| 1.7% | trixdb_storage::key_codec::RawV2Row::read_zigzag_tag |
| 1.6% | trixdb_executor::volcano::agg::AggState<trixdb_ir::expr::arena::BoundExpr>::update<trixdb_ir::expr::arena::BoundExpr> |
| 1.4% | trixdb_storage::key_codec::decode_v2_column |
| 1.1% | trixdb_ir::mysql::aggregate::Accumulator::update |
| 1.1% | trixdb_core::number::Number::try_from_parts<u128> |
| 0.8% | trixdb_core::number::Number::canonical |
| 0.8% | trixdb_executor::volcano::agg::impl$0::initialize::closure$1<trixdb_ir::expr::arena::BoundExpr> |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 97.5% | trixdb_engine::cursor::QueryCursor::next_row |
| 97.5% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::volcano::agg::HashAggregateExec<trixdb_ir::expr::arena::BoundExpr> > |
| 97.5% | trixdb_executor::volcano::agg::HashAggregateExec<trixdb_ir::expr::arena::BoundExpr>::initialize<trixdb_ir::expr::arena::BoundExpr> |
| 97.5% | trixdb_executor::volcano::agg::impl$2::next_into<trixdb_ir::expr::arena::BoundExpr> |
| 97.3% | trixdb_executor::scan::LazyScan::scan_each |
| 97.3% | trixdb_executor::scan::impl$5::drain |
| 97.3% | trixdb_storage::txn::FrozenReadView::scan_visit |
| 97.3% | trixdb_storage::txn::merged_scan_visit |
| 97.3% | trixdb_storage::kv::impl$3::visit |
| 58.7% | trixdb_executor::scan::decode_accepted |
| 11.5% | trixdb_storage::key_codec::V2RowView::parse |
| 11.4% | trixdb_storage::memory_tree::impl$4::next |
| 8.9% | trixdb_executor::volcano::agg::impl$0::initialize::closure$1<trixdb_ir::expr::arena::BoundExpr> |
| 8.1% | trixdb_executor::volcano::agg::AggState<trixdb_ir::expr::arena::BoundExpr>::update<trixdb_ir::expr::arena::BoundExpr> |
| 6.5% | trixdb_ir::mysql::aggregate::Accumulator::update |
| 5.1% | trixdb_storage::key_codec::RawV2Row::decode_into |
| 5.0% | trixdb_storage::key_codec::RawV2Row::read_zigzag_tag |
| 4.0% | trixdb_core::number::impl$43::from |
| 3.8% | trixdb_core::number::Number::try_from_parts<u128> |
| 2.5% | trixdb_storage::key_codec::V2RowView::col_slice |

## memory-mysql-secondary_eq

9.95 s of CPU time.

**Self time**

| self | function |
|---|---|
| 18.0% | ntdll.dll!fun_55ad0 |
| 11.2% | RtlFreeHeap |
| 7.1% | trixdb_storage::memory_tree::Tree::get |
| 7.0% | vcruntime140.dll!fun_1e490 |
| 3.0% | vcruntime140.dll!fun_1c010 |
| 2.3% | RtlAllocateHeap |
| 2.2% | ntdll.dll!fun_553e1 |
| 1.9% | trixdb_storage::memory_tree::Tree::scan |
| 1.4% | GetProcessHeap |
| 1.2% | trixdb_executor::scan::decode_accepted |
| 1.2% | psm::stack_pointer |
| 1.0% | trixdb_ir::expr::arena::ExprRef::node |
| 0.9% | ntdll.dll!fun_5559e |
| 0.9% | std::sys::alloc::windows::process_heap_alloc |
| 0.9% | alloc::string::impl$6::clone |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 65.0% | trixdb_engine::session::Session::execute_prepared |
| 62.7% | trixdb_engine::session::Session::run_admitted |
| 62.4% | trixdb_engine::session::Session::run_compiled |
| 54.2% | trixdb_engine::execution::StatementEnv::dispatch |
| 53.5% | trixdb_sql::query::impl$1::open |
| 53.1% | trixdb_sql::frontend_compiler::plan_query_with_column_usage |
| 32.4% | trixdb_sql::frontend_compiler::bind::bind_query |
| 32.3% | trixdb_sql::frontend_compiler::bind::bind_query_typed |
| 26.7% | trixdb_sql::frontend_compiler::bind::bind_select |
| 26.2% | trixdb_engine::cursor::QueryCursor::next_row |
| 26.2% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExec> |
| 25.8% | trixdb_executor::operators::filter::impl$4::next_into |
| 25.7% | trixdb_executor::scan::impl$5::next_into |
| 25.7% | trixdb_executor::scan::LazyScan::next_row_into |
| 25.2% | trixdb_executor::scan::LazyScan::refill_index_probe |
| 16.0% | trixdb_storage::txn::FrozenReadView::get_with |
| 16.0% | trixdb_sql::frontend_compiler::bind::bind_table_with_joins |
| 15.9% | trixdb_storage::txn::merged_get_with |
| 15.9% | trixdb_storage::kv::impl$3::get_with |
| 15.5% | trixdb_sql::frontend_compiler::bind::bind_table_factor |

## memory-mysql-top_n_sort

9.94 s of CPU time.

**Self time**

| self | function |
|---|---|
| 17.5% | trixdb_storage::key_codec::decode_row_projected_into |
| 14.8% | trixdb_storage::key_codec::decode_v2_column |
| 12.2% | trixdb_executor::operators::sort::compare_rows_for_sort |
| 11.1% | trixdb_executor::operators::filter::impl$4::next_into |
| 7.2% | trixdb_executor::scan::LazyScan::next_row_into |
| 4.8% | trixdb_storage::kv::impl$3::visit |
| 4.8% | trixdb_executor::scan::impl$2::refill_rows::closure$0 |
| 3.5% | trixdb_rowstore::encode::decode_scanned_row_into |
| 3.3% | trixdb_storage::key_codec::PostcardValueCursor::value |
| 3.2% | trixdb_storage::key_codec::V2RowView::parse |
| 3.1% | trixdb_executor::scan::decode_accepted |
| 2.2% | trixdb_ir::expr::arena::ExprRef::node |
| 1.9% | trixdb_storage::key_codec::PostcardValueCursor::varint_u64 |
| 1.6% | trixdb_storage::memory_tree::impl$4::next |
| 1.5% | trixdb_ir::expr::arena::ExprRef::eval_ctx |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 99.2% | trixdb_engine::cursor::QueryCursor::next_row |
| 99.2% | trixdb_executor::operators::filter::impl$4::next_into |
| 99.2% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::LimitExec> |
| 99.1% | trixdb_executor::operators::sort::impl$7::next_into |
| 69.3% | trixdb_executor::scan::impl$5::next_into |
| 69.3% | trixdb_executor::scan::LazyScan::next_row_into |
| 62.1% | trixdb_executor::scan::LazyScan::refill_rows |
| 61.7% | trixdb_storage::txn::FrozenReadView::scan_visit |
| 61.7% | trixdb_storage::txn::merged_scan_visit |
| 61.7% | trixdb_storage::kv::impl$3::visit |
| 53.7% | trixdb_executor::scan::impl$2::refill_rows::closure$0 |
| 48.9% | trixdb_executor::scan::decode_accepted |
| 45.8% | trixdb_rowstore::encode::decode_scanned_row_into |
| 42.3% | trixdb_storage::key_codec::decode_row_projected_into |
| 20.0% | trixdb_storage::key_codec::decode_v2_column |
| 14.6% | trixdb_executor::operators::sort::compare_rows_for_sort |
| 5.3% | trixdb_storage::key_codec::PostcardValueCursor::value |
| 3.2% | trixdb_storage::key_codec::V2RowView::parse |
| 2.9% | trixdb_ir::expr::arena::BoundExpr::eval |
| 2.4% | trixdb_ir::expr::arena::BoundExpr::eval_ref |

## memory-mysql-upsert_commit

9.95 s of CPU time.

**Self time**

| self | function |
|---|---|
| 16.7% | ntdll.dll!fun_55ad0 |
| 11.0% | RtlFreeHeap |
| 3.4% | vcruntime140.dll!fun_1e490 |
| 2.5% | trixdb_engine::rights::FunctionOutput::clear_origin |
| 2.1% | RtlAllocateHeap |
| 2.0% | vcruntime140.dll!fun_1c010 |
| 1.8% | trixdb_storage::txn::CoordinatorState::process_batch_with_txns |
| 1.8% | ntdll.dll!fun_553e1 |
| 1.8% | trixdb_storage::memory_tree::insert_recursive |
| 1.7% | core::hash::sip::impl$5::write<core::hash::sip::Sip13Rounds> |
| 1.7% | core::hash::BuildHasher::hash_one<std::hash::random::RandomState,ref$<tuple$<u64,alloc::vec::Vec<u8,alloc::alloc::Global> > > > |
| 1.5% | RtlQueryPerformanceCounter |
| 1.5% | trixdb_storage::memory_tree::Tree::get |
| 1.4% | GetProcessHeap |
| 1.4% | trixdb_engine::session::Session::run_compiled |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 88.8% | trixdb_engine::session::Session::run_admitted |
| 65.8% | trixdb_engine::session::Session::execute_prepared |
| 59.0% | trixdb_engine::session::Session::run_compiled |
| 41.1% | trixdb_engine::execution::StatementEnv::dispatch |
| 35.6% | trixdb_engine::dml::insert_tracked |
| 33.0% | trixdb_engine::session::Session::execute |
| 29.7% | trixdb_engine::session::Session::execute_statement |
| 27.2% | trixdb_engine::session::SessionCore::apply_txn_action |
| 26.8% | trixdb_engine::session::SessionCore::commit_outcome |
| 23.4% | trixdb_storage::txn::Transaction::submit_commit |
| 19.3% | trixdb_storage::txn::CoordinatorState::process_batch_with_txns |
| 19.1% | trixdb_engine::upsert::apply |
| 6.5% | trixdb_engine::dml::TableWriter::update |
| 6.0% | trixdb_executor::rewrite_visible_payload |
| 5.8% | trixdb_storage::txn::LockTable::acquire_impl |
| 5.3% | trixdb_engine::config::LanguageState::capture_runtime_frame |
| 4.9% | trixdb_rowstore::mutate::find_conflicting_row |
| 4.6% | trixdb_storage::txn::Transaction::lock_key |
| 4.3% | trixdb_storage::kv::impl$4::apply_batch |
| 4.1% | trixdb_rowstore::mutate::find_conflicting_row::closure$0 |

## memory-oracle-exists_correlated

9.95 s of CPU time.

**Self time**

| self | function |
|---|---|
| 16.6% | trixdb_storage::memory_tree::Tree::get |
| 16.3% | vcruntime140.dll!fun_1e490 |
| 7.7% | ntdll.dll!fun_55ad0 |
| 7.5% | trixdb_sql::frontend_compiler::direct::eval_residual_and_decode |
| 5.7% | RtlFreeHeap |
| 5.1% | trixdb_rowstore::keyutil::index_key_pk_suffix_slice |
| 4.5% | trixdb_storage::key_codec::RawV2Row::decode_into |
| 2.4% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::index_range::IndexRangeExec<trixdb_sql::frontend_compiler::direct::DirectRowDecoder<alloc |
| 2.1% | query_patterns::run_pattern::closure$1 |
| 2.1% | trixdb_storage::txn::FrozenReadView::get_with |
| 1.9% | trixdb_storage::key_codec::V2RowView::col_slice |
| 1.8% | trixdb_executor::index_range::impl$1::refill::closure$0<trixdb_sql::frontend_compiler::direct::DirectRowDecoder<alloc::sync::Arc<trixdb_sql::frontend_compiler:: |
| 1.7% | trixdb_storage::kv::impl$3::get_with |
| 1.7% | trixdb_storage::key_codec::decode_v2_column |
| 1.5% | trixdb_storage::memory_tree::impl$4::next |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 76.4% | trixdb_engine::cursor::QueryCursor::next_row |
| 76.2% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::index_range::IndexRangeExec<trixdb_sql::frontend_compiler::direct::DirectRowDecoder<alloc |
| 70.7% | trixdb_executor::index_range::impl$2::next_into<trixdb_sql::frontend_compiler::direct::DirectRowDecoder<alloc::sync::Arc<trixdb_sql::frontend_compiler::direct:: |
| 68.3% | trixdb_executor::index_range::IndexWalk::advance |
| 68.2% | trixdb_storage::txn::FrozenReadView::scan_visit |
| 68.2% | trixdb_storage::txn::merged_scan_visit |
| 68.2% | trixdb_storage::kv::impl$3::visit |
| 65.3% | trixdb_executor::index_range::impl$0::advance::closure$0 |
| 59.1% | trixdb_storage::txn::FrozenReadView::get_with |
| 57.0% | trixdb_storage::txn::merged_get_with |
| 56.6% | trixdb_storage::kv::impl$3::get_with |
| 32.5% | trixdb_storage::memory_tree::Tree::get |
| 22.4% | trixdb_executor::index_range::impl$0::advance::closure$0::closure$0::closure$0 |
| 21.9% | trixdb_executor::index_range::impl$1::refill::closure$0<trixdb_sql::frontend_compiler::direct::DirectRowDecoder<alloc::sync::Arc<trixdb_sql::frontend_compiler:: |
| 16.7% | trixdb_sql::frontend_compiler::direct::eval_residual_and_decode |
| 8.4% | trixdb_storage::key_codec::RawV2Row::decode_into |
| 5.1% | trixdb_rowstore::keyutil::index_key_pk_suffix_slice |
| 3.2% | trixdb_sql::frontend_compiler::direct::project_row_vals |
| 2.9% | trixdb_executor::volcano::runtime::RowBuf::with_capacity |
| 2.0% | trixdb_storage::key_codec::decode_v2_column |

## memory-oracle-group_by_status

9.97 s of CPU time.

**Self time**

| self | function |
|---|---|
| 11.7% | trixdb_storage::key_codec::decode_row_projected_into |
| 11.6% | RtlFreeHeap |
| 11.4% | ntdll.dll!fun_55ad0 |
| 8.4% | trixdb_executor::volcano::agg::impl$0::initialize::closure$5<trixdb_ir::expr::arena::BoundExpr> |
| 7.9% | trixdb_storage::key_codec::decode_v2_column |
| 6.3% | trixdb_executor::volcano::agg::AggState<trixdb_ir::expr::arena::BoundExpr>::update<trixdb_ir::expr::arena::BoundExpr> |
| 4.4% | trixdb_rowstore::encode::decode_scanned_row_into |
| 3.0% | trixdb_storage::kv::impl$3::visit |
| 2.6% | ntdll.dll!fun_553e1 |
| 2.5% | core::iter::adapters::map::impl$2::try_fold<enum2$<core::result::Result<enum2$<trixdb_core::types::Value>,enum2$<trixdb_core::error::DbError> > >,core::iter::ad |
| 2.0% | trixdb_storage::key_codec::V2RowView::parse |
| 1.8% | trixdb_storage::memory_tree::impl$4::next |
| 1.7% | trixdb_storage::key_codec::PostcardValueCursor::value |
| 1.5% | RtlAllocateHeap |
| 1.5% | core::ops::function::FnOnce::call_once<trixdb_executor::operators::filter::impl$11::drain::closure_env$0,tuple$<ref_mut$<trixdb_core::types::Row> > > |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 99.3% | trixdb_engine::cursor::QueryCursor::next_row |
| 99.3% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExec> |
| 99.3% | trixdb_executor::operators::sort::impl$7::next_into |
| 99.3% | trixdb_executor::operators::filter::impl$4::next_into |
| 99.3% | trixdb_executor::volcano::agg::HashAggregateExec<trixdb_ir::expr::arena::BoundExpr>::initialize<trixdb_ir::expr::arena::BoundExpr> |
| 99.3% | trixdb_executor::volcano::agg::impl$2::next_into<trixdb_ir::expr::arena::BoundExpr> |
| 99.2% | trixdb_executor::operators::filter::impl$11::drain |
| 99.2% | trixdb_executor::scan::impl$5::drain |
| 99.2% | trixdb_executor::scan::LazyScan::scan_each |
| 99.2% | trixdb_storage::txn::FrozenReadView::scan_visit |
| 99.2% | trixdb_storage::txn::merged_scan_visit |
| 99.2% | trixdb_storage::kv::impl$3::visit |
| 50.7% | trixdb_executor::volcano::agg::impl$0::initialize::closure$5<trixdb_ir::expr::arena::BoundExpr> |
| 40.5% | trixdb_executor::scan::decode_accepted |
| 39.1% | trixdb_rowstore::encode::decode_scanned_row_into |
| 34.8% | trixdb_storage::key_codec::decode_row_projected_into |
| 16.7% | trixdb_storage::key_codec::decode_v2_column |
| 8.8% | trixdb_storage::key_codec::PostcardValueCursor::value |
| 6.4% | trixdb_executor::volcano::agg::AggState<trixdb_ir::expr::arena::BoundExpr>::update<trixdb_ir::expr::arena::BoundExpr> |
| 5.0% | trixdb_ir::expr::arena::BoundExpr::eval |

## memory-oracle-in_list_10

9.95 s of CPU time.

**Self time**

| self | function |
|---|---|
| 66.6% | trixdb_ir::expr::arena::ExprRef::eval_ctx |
| 6.3% | trixdb_storage::key_codec::decode_v2_column |
| 4.4% | trixdb_storage::key_codec::decode_row_projected_reuse |
| 3.2% | trixdb_executor::scan::decode_accepted |
| 3.1% | trixdb_storage::kv::impl$3::visit |
| 3.1% | trixdb_ir::expr::coerce::column_domain |
| 2.8% | trixdb_ir::expr::arena::ExprRef::node |
| 1.8% | trixdb_storage::key_codec::PostcardValueCursor::value |
| 1.6% | trixdb_executor::scan::impl$2::refill_rows::closure$0 |
| 1.5% | trixdb_storage::memory_tree::impl$4::next |
| 1.1% | trixdb_ir::expr::arena::ExprRef::eval_ref_ctx |
| 1.1% | trixdb_storage::key_codec::V2RowView::parse |
| 0.6% | trixdb_storage::key_codec::PostcardValueCursor::varint_u64 |
| 0.4% | trixdb_storage::key_codec::V2RowView::col_slice |
| 0.3% | ntdll.dll!fun_55ad0 |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 98.4% | trixdb_engine::cursor::QueryCursor::next_row |
| 98.4% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExec> |
| 98.4% | trixdb_executor::operators::filter::impl$11::next_into |
| 98.4% | trixdb_executor::operators::filter::impl$4::next_into |
| 98.3% | trixdb_executor::scan::LazyScan::next_row_into |
| 98.3% | trixdb_executor::scan::impl$5::next_into |
| 98.3% | trixdb_executor::scan::LazyScan::refill_rows |
| 98.3% | trixdb_storage::txn::FrozenReadView::scan_visit |
| 98.3% | trixdb_storage::txn::merged_scan_visit |
| 98.3% | trixdb_storage::kv::impl$3::visit |
| 93.5% | trixdb_executor::scan::impl$2::refill_rows::closure$0 |
| 91.8% | trixdb_executor::scan::decode_accepted |
| 73.9% | trixdb_executor::scan::ScanFilter::accepts_row |
| 73.9% | trixdb_ir::expr::arena::BoundExpr::eval |
| 73.9% | trixdb_ir::expr::arena::ExprRef::eval_ctx |
| 14.6% | trixdb_storage::key_codec::decode_row_projected_reuse |
| 8.7% | trixdb_storage::key_codec::decode_v2_column |
| 3.5% | trixdb_ir::expr::coerce::column_domain |
| 3.2% | trixdb_ir::expr::arena::ExprRef::eval_ref_ctx |
| 2.8% | trixdb_ir::expr::arena::ExprRef::node |

## memory-oracle-insert_100_commit

2.09 s of CPU time.

**Self time**

| self | function |
|---|---|
| 16.0% | ntdll.dll!fun_55ad0 |
| 9.6% | RtlFreeHeap |
| 9.0% | vcruntime140.dll!fun_1e490 |
| 3.0% | trixdb_storage::memory_tree::insert_recursive |
| 3.0% | core::hash::sip::impl$5::write<core::hash::sip::Sip13Rounds> |
| 2.8% | core::hash::BuildHasher::hash_one<std::hash::random::RandomState,ref$<tuple$<u64,alloc::vec::Vec<u8,alloc::alloc::Global> > > > |
| 1.8% | RtlAllocateHeap |
| 1.7% | vcruntime140.dll!fun_1c010 |
| 1.4% | ntdll.dll!fun_553e1 |
| 1.4% | trixdb_storage::memory_tree::Tree::get |
| 1.3% | trixdb_engine::session::Session::run_compiled |
| 1.2% | GetProcessHeap |
| 1.1% | trixdb_engine::dml::InsertProgram::prepare_row_into |
| 1.1% | trixdb_core::number::Number::try_from_parts<u128> |
| 1.0% | trixdb_engine::rights::FunctionOutput::clear_origin |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 88.1% | trixdb_engine::session::Session::run_admitted |
| 73.1% | trixdb_engine::session::Session::execute_prepared |
| 66.5% | trixdb_engine::session::Session::run_compiled |
| 47.1% | trixdb_engine::execution::StatementEnv::dispatch |
| 46.2% | trixdb_engine::dml::insert_tracked |
| 21.1% | trixdb_engine::session::Session::execute |
| 20.9% | trixdb_engine::session::Session::execute_statement |
| 20.8% | trixdb_engine::session::SessionCore::commit_outcome |
| 20.8% | trixdb_engine::session::SessionCore::apply_txn_action |
| 20.7% | trixdb_engine::dml::TableWriter::insert |
| 20.7% | trixdb_storage::txn::Transaction::submit_commit |
| 20.7% | trixdb_engine::dml::insert_row_effects_parts |
| 20.2% | trixdb_storage::txn::CoordinatorState::process_batch_with_txns |
| 12.9% | trixdb_rowstore::mutate::write_row_and_indexes_visible |
| 12.8% | trixdb_rowstore::mutate::write_row_and_indexes_impl |
| 9.2% | trixdb_storage::kv::impl$4::apply_batch |
| 9.0% | trixdb_storage::txn::Transaction::lock_key |
| 7.9% | trixdb_storage::memory_tree::insert_recursive |
| 7.9% | trixdb_storage::memory_tree::Tree::insert |
| 7.7% | trixdb_storage::txn::LockTable::acquire_impl |

## memory-oracle-insert_commit

9.98 s of CPU time.

**Self time**

| self | function |
|---|---|
| 17.3% | ntdll.dll!fun_55ad0 |
| 10.8% | RtlFreeHeap |
| 5.4% | vcruntime140.dll!fun_1e490 |
| 2.5% | core::hash::sip::impl$5::write<core::hash::sip::Sip13Rounds> |
| 2.2% | trixdb_storage::memory_tree::insert_recursive |
| 2.2% | core::hash::BuildHasher::hash_one<std::hash::random::RandomState,ref$<tuple$<u64,alloc::vec::Vec<u8,alloc::alloc::Global> > > > |
| 2.0% | ntdll.dll!fun_553e1 |
| 1.8% | RtlAllocateHeap |
| 1.5% | trixdb_engine::session::Session::run_compiled |
| 1.4% | trixdb_engine::rights::FunctionOutput::clear_origin |
| 1.4% | vcruntime140.dll!fun_1c010 |
| 1.3% | GetProcessHeap |
| 1.0% | trixdb_storage::txn::CoordinatorState::process_batch_with_txns |
| 1.0% | RtlQueryPerformanceCounter |
| 0.9% | trixdb_core::number::Number::try_from_parts<u128> |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 89.9% | trixdb_engine::session::Session::run_admitted |
| 72.7% | trixdb_engine::session::Session::execute_prepared |
| 64.1% | trixdb_engine::session::Session::run_compiled |
| 45.7% | trixdb_engine::execution::StatementEnv::dispatch |
| 26.3% | trixdb_engine::session::Session::execute |
| 25.0% | trixdb_engine::session::Session::execute_statement |
| 24.0% | trixdb_engine::session::SessionCore::apply_txn_action |
| 24.0% | trixdb_engine::session::SessionCore::commit_outcome |
| 23.4% | trixdb_engine::dml::delete_tracked |
| 21.9% | trixdb_storage::txn::Transaction::submit_commit |
| 21.3% | trixdb_engine::dml::insert_tracked |
| 19.2% | trixdb_storage::txn::CoordinatorState::process_batch_with_txns |
| 6.9% | trixdb_engine::dml::TableWriter::insert |
| 6.9% | trixdb_engine::dml::insert_row_effects_parts |
| 6.5% | trixdb_engine::dml::TableWriter::delete |
| 6.5% | trixdb_rowstore::mutate::delete_row_and_indexes |
| 6.4% | trixdb_storage::txn::LockTable::acquire_impl |
| 6.1% | trixdb_storage::txn::Transaction::lock_key |
| 5.8% | trixdb_compiler_port::frame::Frame::expr |
| 5.6% | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > |

## memory-oracle-join_group_region

9.97 s of CPU time.

**Self time**

| self | function |
|---|---|
| 16.8% | trixdb_storage::memory_tree::Tree::get |
| 15.4% | vcruntime140.dll!fun_1e490 |
| 13.4% | ntdll.dll!fun_55ad0 |
| 6.8% | RtlFreeHeap |
| 3.2% | trixdb_storage::key_codec::decode_row_projected_into |
| 2.5% | core::iter::adapters::cloned::impl$1::fold<core::slice::iter::Iter<enum2$<trixdb_core::types::Value> >,enum2$<trixdb_core::types::Value>,tuple$<>,core::iter::tr |
| 2.1% | ntdll.dll!fun_553e1 |
| 1.9% | trixdb_core::numeric::coerce_numeric |
| 1.7% | core::iter::adapters::map::impl$2::fold<enum2$<trixdb_core::types::Value>,core::slice::iter::Iter<usize>,trixdb_executor::statistics::gather::closure$1::closure |
| 1.6% | core::iter::adapters::map::impl$2::try_fold<enum2$<core::result::Result<enum2$<trixdb_core::types::Value>,enum2$<trixdb_core::error::DbError> > >,core::iter::ad |
| 1.5% | trixdb_storage::memory_tree::Tree::scan |
| 1.5% | trixdb_executor::volcano::agg::impl$0::initialize::closure$5<trixdb_ir::expr::arena::BoundExpr> |
| 1.3% | trixdb_core::number::Number::try_from_parts<u128> |
| 1.3% | trixdb_storage::key_codec::decode_v2_column |
| 1.3% | enum2$<trixdb_core::domain::Domain>::eq_grouped |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 99.6% | trixdb_executor::operators::sort::impl$7::next_into |
| 99.6% | trixdb_executor::operators::filter::impl$4::next_into |
| 99.6% | trixdb_engine::cursor::QueryCursor::next_row |
| 99.6% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExec> |
| 99.6% | trixdb_executor::volcano::agg::HashAggregateExec<trixdb_ir::expr::arena::BoundExpr>::initialize<trixdb_ir::expr::arena::BoundExpr> |
| 99.6% | trixdb_executor::volcano::agg::impl$2::next_into<trixdb_ir::expr::arena::BoundExpr> |
| 99.6% | trixdb_executor::volcano::runtime::Executor::drain<trixdb_executor::volcano::join::IndexedNestedLoopExec<trixdb_ir::expr::arena::BoundExpr> > |
| 99.6% | trixdb_executor::operators::filter::impl$11::drain |
| 90.3% | trixdb_executor::volcano::join::impl$5::next_into<trixdb_ir::expr::arena::BoundExpr> |
| 59.6% | trixdb_executor::inl::impl$0::next_row |
| 58.5% | trixdb_executor::scan::LazyScan::next_row |
| 57.4% | trixdb_executor::scan::LazyScan::refill_index_probe |
| 38.9% | trixdb_storage::txn::FrozenReadView::get_with |
| 38.6% | trixdb_storage::txn::merged_get_with |
| 38.5% | trixdb_storage::kv::impl$3::get_with |
| 29.0% | trixdb_storage::memory_tree::Tree::get |
| 15.5% | trixdb_executor::volcano::join::IndexedNestedLoopExec<trixdb_ir::expr::arena::BoundExpr>::key_matches_in<trixdb_ir::expr::arena::BoundExpr> |
| 10.7% | trixdb_storage::txn::FrozenReadView::scan_visit |
| 10.6% | trixdb_storage::txn::merged_scan_visit |
| 10.6% | trixdb_storage::kv::impl$3::visit |

## memory-oracle-left_join_3

10.02 s of CPU time.

**Self time**

| self | function |
|---|---|
| 9.6% | ntdll.dll!fun_55ad0 |
| 8.2% | trixdb_storage::key_codec::decode_v2_column |
| 6.5% | RtlFreeHeap |
| 5.8% | trixdb_storage::key_codec::decode_row_projected_into |
| 5.3% | core::ptr::drop_glue<trixdb_executor::volcano::join::HashJoinExec<trixdb_ir::expr::arena::BoundExpr> > |
| 5.2% | trixdb_executor::volcano::join::HashJoinExec<trixdb_ir::expr::arena::BoundExpr>::initialize_right<trixdb_ir::expr::arena::BoundExpr> |
| 4.7% | enum2$<trixdb_core::domain::Domain>::hash_grouped |
| 3.8% | trixdb_executor::scan::LazyScan::next_row_into |
| 3.2% | vcruntime140.dll!fun_1e490 |
| 2.7% | ntdll.dll!fun_d1551 |
| 2.5% | trixdb_executor::scan::impl$2::refill_rows::closure$0 |
| 2.4% | ntoskrnl.exe!fun_6c8dc0 |
| 2.1% | trixdb_storage::kv::impl$3::visit |
| 2.0% | trixdb_core::numeric::domain_value_hash |
| 2.0% | trixdb_core::numeric::coerce_numeric |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 85.0% | trixdb_engine::cursor::QueryCursor::next_row |
| 85.0% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExec> |
| 85.0% | trixdb_executor::operators::filter::impl$11::next_into |
| 85.0% | trixdb_executor::volcano::join::impl$14::next_into<trixdb_ir::expr::arena::BoundExpr> |
| 85.0% | trixdb_executor::operators::filter::impl$4::next_into |
| 83.3% | trixdb_executor::volcano::join::HashJoinExec<trixdb_ir::expr::arena::BoundExpr>::initialize_right<trixdb_ir::expr::arena::BoundExpr> |
| 40.5% | trixdb_executor::scan::impl$5::next_into |
| 40.2% | trixdb_executor::scan::LazyScan::next_row_into |
| 36.5% | trixdb_executor::scan::LazyScan::refill_rows |
| 36.3% | trixdb_storage::txn::FrozenReadView::scan_visit |
| 36.3% | trixdb_storage::txn::merged_scan_visit |
| 36.3% | trixdb_storage::kv::impl$3::visit |
| 32.8% | trixdb_executor::scan::impl$2::refill_rows::closure$0 |
| 30.2% | trixdb_executor::scan::decode_accepted |
| 27.9% | trixdb_rowstore::encode::decode_scanned_row_into |
| 26.5% | trixdb_storage::key_codec::decode_row_projected_into |
| 9.9% | trixdb_storage::key_codec::decode_v2_column |
| 8.4% | trixdb_core::numeric::coerce_numeric |
| 6.4% | trixdb_core::number::Number::try_from_parts<u128> |
| 3.4% | trixdb_core::numeric::domain_value_hash |

## memory-oracle-lob_read_100k

9.96 s of CPU time.

**Self time**

| self | function |
|---|---|
| 56.7% | query_patterns::run_pattern::closure$1 |
| 28.2% | core::fmt::impl$19::fmt |
| 3.4% | vcruntime140.dll!fun_1bc50 |
| 3.0% | core::str::converts::from_utf8 |
| 1.3% | RtlCopyMemory |
| 0.8% | ntdll.dll!fun_55ad0 |
| 0.8% | ntdll.dll!fun_7210 |
| 0.6% | RtlFreeHeap |
| 0.6% | ntdll.dll!fun_a7ac |
| 0.4% | ntdll.dll!fun_8640 |
| 0.2% | vcruntime140.dll!fun_1e490 |
| 0.1% | vcruntime140.dll!fun_1c010 |
| 0.1% | trixdb_engine::session::Session::run_compiled |
| 0.1% | trixdb_storage::memory_tree::Tree::get |
| 0.1% | ntdll.dll!fun_9609c |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 9.5% | trixdb_engine::session::Session::execute_prepared |
| 8.9% | trixdb_engine::session::Session::run_admitted |
| 8.8% | trixdb_engine::session::Session::run_compiled |
| 7.8% | trixdb_engine::execution::StatementEnv::dispatch |
| 7.6% | trixdb_sql::query::impl$1::open |
| 6.1% | trixdb_sql::frontend_compiler::direct::try_execute_direct_point |
| 5.6% | trixdb_executor::read_row_bytes_with |
| 5.6% | trixdb_storage::txn::Transaction::get_with |
| 5.6% | trixdb_storage::kv::impl$3::get_with |
| 5.6% | trixdb_storage::txn::merged_get_with |
| 5.4% | trixdb_sql::frontend_compiler::direct::eval_residual_and_decode |
| 5.4% | trixdb_sql::frontend_compiler::direct::try_execute_direct_point::closure$2 |
| 5.3% | trixdb_storage::key_codec::RawV2Row::decode_into |
| 5.3% | trixdb_storage::key_codec::decode_v2_column |
| 5.2% | trixdb_storage::key_codec::PostcardValueCursor::value |
| 1.3% | trixdb_sql::frontend_compiler::direct::oracle_prepared_plan |
| 0.7% | trixdb_dialect_oracle::typing::complete_runtime |
| 0.7% | trixdb_dialect_oracle::typing::complete_tree<trixdb_dialect_oracle::typing::RuntimeHost> |
| 0.4% | trixdb_ir::expr::arena::ExprRef::try_rebuild<trixdb_dialect_oracle::typing::complete_tree::closure_env$0<trixdb_dialect_oracle::typing::RuntimeHost> > |
| 0.3% | trixdb_ir::expr::arena::BoundExpr::assemble<array$<trixdb_ir::expr::arena::BoundExpr,2> > |

## memory-oracle-lob_write_100k

9.97 s of CPU time.

**Self time**

| self | function |
|---|---|
| 40.4% | vcruntime140.dll!fun_1bc50 |
| 10.9% | core::str::count::do_count_chars |
| 6.7% | core::str::converts::from_utf8 |
| 5.8% | ntdll.dll!fun_7210 |
| 5.2% | ntdll.dll!fun_55ad0 |
| 3.2% | RtlFreeHeap |
| 3.1% | ntdll.dll!fun_a7ac |
| 1.2% | vcruntime140.dll!fun_1e490 |
| 0.9% | ntdll.dll!fun_8640 |
| 0.6% | ntdll.dll!fun_9609c |
| 0.6% | trixdb_engine::rights::FunctionOutput::clear_origin |
| 0.5% | trixdb_storage::txn::CoordinatorState::process_batch_with_txns |
| 0.5% | RtlAllocateHeap |
| 0.5% | ntdll.dll!fun_553e1 |
| 0.5% | trixdb_storage::memory_tree::insert_recursive |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 95.9% | trixdb_engine::session::Session::run_admitted |
| 84.2% | trixdb_engine::session::Session::execute_prepared |
| 82.2% | trixdb_engine::session::Session::run_compiled |
| 78.3% | trixdb_engine::execution::StatementEnv::dispatch |
| 78.0% | trixdb_engine::dml::update_tracked |
| 20.8% | trixdb_core::types::impl$37::clone |
| 14.3% | trixdb_engine::session::Session::execute |
| 13.5% | trixdb_executor::scan::scan_table_rows |
| 13.5% | trixdb_engine::session::Session::execute_statement |
| 13.0% | trixdb_storage::txn::FrozenReadView::get_with |
| 13.0% | trixdb_storage::kv::impl$3::get_with |
| 13.0% | trixdb_storage::txn::merged_get_with |
| 13.0% | trixdb_engine::session::SessionCore::apply_txn_action |
| 13.0% | trixdb_engine::session::SessionCore::commit_outcome |
| 12.3% | trixdb_executor::scan::scan_index_range::closure$0::closure$0::closure$0 |
| 12.3% | trixdb_rowstore::encode::decode_scanned_row |
| 12.3% | trixdb_storage::key_codec::decode_row |
| 12.3% | trixdb_storage::key_codec::decode_row_into |
| 12.1% | trixdb_storage::key_codec::decode_v2_column |
| 12.0% | trixdb_storage::key_codec::PostcardValueCursor::value |

## memory-oracle-pk_point

9.96 s of CPU time.

**Self time**

| self | function |
|---|---|
| 17.4% | ntdll.dll!fun_55ad0 |
| 11.7% | RtlFreeHeap |
| 5.1% | vcruntime140.dll!fun_1e490 |
| 3.8% | trixdb_storage::memory_tree::Tree::get |
| 2.6% | RtlAllocateHeap |
| 2.4% | vcruntime140.dll!fun_1c010 |
| 2.0% | trixdb_engine::rights::FunctionOutput::clear_origin |
| 1.9% | ntdll.dll!fun_553e1 |
| 1.6% | trixdb_engine::session::Session::run_compiled |
| 1.6% | GetProcessHeap |
| 1.3% | alloc::vec::impl$12::clone<trixdb_core::types::ColumnMeta,alloc::alloc::Global> |
| 1.3% | trixdb_ir::expr::arena::ExprRef::try_rebuild<trixdb_dialect_oracle::typing::complete_tree::closure_env$0<trixdb_dialect_oracle::typing::RuntimeHost> > |
| 1.1% | trixdb_sql::frontend_compiler::direct::eval_residual_and_decode |
| 1.1% | std::sys::alloc::windows::process_heap_alloc |
| 1.1% | query_patterns::run_pattern::closure$1 |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 87.9% | trixdb_engine::session::Session::execute_prepared |
| 77.7% | trixdb_engine::session::Session::run_admitted |
| 76.2% | trixdb_engine::session::Session::run_compiled |
| 57.8% | trixdb_engine::execution::StatementEnv::dispatch |
| 56.5% | trixdb_sql::query::impl$1::open |
| 30.1% | trixdb_sql::frontend_compiler::direct::oracle_prepared_plan |
| 22.4% | trixdb_sql::frontend_compiler::direct::try_execute_direct_point |
| 15.6% | trixdb_dialect_oracle::typing::complete_runtime |
| 15.6% | trixdb_dialect_oracle::typing::complete_tree<trixdb_dialect_oracle::typing::RuntimeHost> |
| 12.0% | trixdb_executor::read_row_bytes_with |
| 11.9% | trixdb_storage::txn::Transaction::get_with |
| 11.7% | trixdb_storage::txn::merged_get_with |
| 11.7% | trixdb_storage::kv::impl$3::get_with |
| 9.3% | trixdb_ir::expr::arena::ExprRef::try_rebuild<trixdb_dialect_oracle::typing::complete_tree::closure_env$0<trixdb_dialect_oracle::typing::RuntimeHost> > |
| 7.3% | trixdb_storage::memory_tree::Tree::get |
| 7.0% | trixdb_ir::expr::arena::BoundExpr::assemble<array$<trixdb_ir::expr::arena::BoundExpr,2> > |
| 5.8% | trixdb_ir::expr::arena::impl$11::try_rebuild::closure$0<trixdb_dialect_oracle::typing::complete_tree::closure_env$0<trixdb_dialect_oracle::typing::RuntimeHost>  |
| 5.1% | trixdb_engine::session::Session::authorize |
| 4.5% | trixdb_engine::session::Session::validate_handle_generation |
| 4.2% | trixdb_sql::frontend_compiler::direct::try_execute_direct_point::closure$2 |

## memory-oracle-pk_range_100

9.95 s of CPU time.

**Self time**

| self | function |
|---|---|
| 14.0% | ntdll.dll!fun_55ad0 |
| 10.6% | RtlFreeHeap |
| 6.0% | trixdb_executor::operators::filter::impl$4::next_into |
| 5.6% | trixdb_storage::key_codec::decode_v2_column |
| 4.2% | query_patterns::run_pattern::closure$1 |
| 3.9% | trixdb_storage::key_codec::decode_row_projected_into |
| 3.1% | ntdll.dll!fun_5a5c0 |
| 2.9% | ntdll.dll!fun_553e1 |
| 2.1% | alloc::raw_vec::impl$4::reserve::do_reserve_and_handle<alloc::alloc::Global> |
| 1.9% | RtlAllocateHeap |
| 1.8% | alloc::raw_vec::RawVecInner::finish_grow<alloc::alloc::Global> |
| 1.6% | trixdb_storage::key_codec::V2RowView::parse |
| 1.6% | trixdb_executor::scan::impl$2::refill_rows::closure$0 |
| 1.6% | vcruntime140.dll!fun_1e490 |
| 1.6% | trixdb_storage::memory_tree::Tree::scan |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 44.7% | trixdb_engine::cursor::QueryCursor::next_row |
| 44.5% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExec> |
| 42.4% | trixdb_executor::operators::filter::impl$4::next_into |
| 35.1% | trixdb_executor::operators::filter::impl$11::next_into |
| 30.2% | trixdb_executor::scan::impl$5::next_into |
| 30.1% | trixdb_executor::scan::LazyScan::next_row_into |
| 28.0% | trixdb_executor::scan::LazyScan::refill_rows |
| 27.5% | trixdb_storage::txn::FrozenReadView::scan_visit |
| 27.4% | trixdb_storage::txn::merged_scan_visit |
| 27.4% | trixdb_storage::kv::impl$3::visit |
| 21.9% | trixdb_executor::scan::impl$2::refill_rows::closure$0 |
| 19.8% | trixdb_executor::scan::decode_accepted |
| 18.5% | trixdb_rowstore::encode::decode_scanned_row_into |
| 17.3% | trixdb_storage::key_codec::decode_row_projected_into |
| 11.4% | trixdb_engine::session::Session::execute_prepared |
| 10.5% | trixdb_engine::session::Session::run_admitted |
| 10.4% | trixdb_engine::session::Session::run_compiled |
| 8.6% | trixdb_engine::execution::StatementEnv::dispatch |
| 8.4% | trixdb_sql::query::impl$1::open |
| 8.3% | trixdb_sql::frontend_compiler::program::QueryProgram::open |

## memory-oracle-scalar_subquery

9.95 s of CPU time.

**Self time**

| self | function |
|---|---|
| 16.0% | trixdb_storage::memory_tree::Tree::get |
| 14.3% | ntdll.dll!fun_55ad0 |
| 12.6% | vcruntime140.dll!fun_1e490 |
| 8.8% | RtlFreeHeap |
| 3.9% | trixdb_storage::key_codec::decode_row_projected_into |
| 2.4% | trixdb_rowstore::keyutil::index_key_pk_suffix_slice |
| 2.1% | vcruntime140.dll!fun_1c010 |
| 2.1% | trixdb_storage::memory_tree::Tree::scan |
| 1.8% | ntdll.dll!fun_553e1 |
| 1.7% | RtlAllocateHeap |
| 1.2% | GetProcessHeap |
| 1.0% | trixdb_storage::key_codec::decode_v2_column |
| 0.8% | trixdb_storage::memory_tree::impl$4::next |
| 0.7% | alloc::slice::impl$0::to_vec_in::impl$0::to_vec<trixdb_core::types::ColumnMeta,alloc::alloc::Global> |
| 0.7% | std::sys::alloc::windows::process_heap_alloc |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 93.6% | trixdb_engine::cursor::QueryCursor::next_row |
| 93.5% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExec> |
| 93.1% | trixdb_executor::operators::filter::impl$4::next_into |
| 90.0% | trixdb_ir::expr::arena::BoundExpr::eval |
| 89.8% | trixdb_ir::expr::arena::ExprRef::eval_ctx |
| 89.7% | trixdb_executor::operators::filter::impl$6::eval_slot |
| 89.6% | trixdb_sql::subquery_runner::impl$2::scalar |
| 54.4% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::volcano::agg::HashAggregateExec<trixdb_ir::expr::arena::BoundExpr> > |
| 53.9% | trixdb_executor::volcano::agg::impl$2::next_into<trixdb_ir::expr::arena::BoundExpr> |
| 53.7% | trixdb_executor::volcano::agg::HashAggregateExec<trixdb_ir::expr::arena::BoundExpr>::initialize<trixdb_ir::expr::arena::BoundExpr> |
| 49.3% | trixdb_storage::txn::FrozenReadView::scan_visit |
| 49.3% | trixdb_storage::txn::merged_scan_visit |
| 49.3% | trixdb_storage::kv::impl$3::visit |
| 48.7% | trixdb_executor::operators::filter::impl$11::drain |
| 48.7% | trixdb_executor::scan::impl$5::drain |
| 48.6% | trixdb_executor::scan::LazyScan::scan_each |
| 41.9% | trixdb_executor::scan::impl$2::scan_each_inner::closure$2 |
| 32.8% | trixdb_storage::txn::FrozenReadView::get_with |
| 32.7% | trixdb_storage::txn::merged_get_with |
| 32.5% | trixdb_storage::kv::impl$3::get_with |

## memory-oracle-scan_filter

9.94 s of CPU time.

**Self time**

| self | function |
|---|---|
| 24.7% | trixdb_ir::expr::arena::ExprRef::eval_ctx |
| 12.1% | trixdb_storage::key_codec::decode_v2_column |
| 11.1% | trixdb_storage::key_codec::decode_row_projected_reuse |
| 10.8% | trixdb_storage::key_codec::V2RowView::parse |
| 6.7% | trixdb_storage::kv::impl$3::visit |
| 5.0% | trixdb_ir::expr::coerce::column_domain |
| 4.5% | trixdb_executor::scan::decode_accepted |
| 4.0% | trixdb_storage::key_codec::PostcardValueCursor::value |
| 3.8% | trixdb_storage::memory_tree::impl$4::next |
| 2.9% | trixdb_ir::expr::arena::ExprRef::node |
| 2.1% | trixdb_executor::scan::ScanFilter::accepts_row |
| 2.0% | trixdb_ir::expr::coerce::Comparer::between |
| 1.3% | core::ops::function::FnOnce::call_once<trixdb_executor::scan::impl$2::scan_each_inner::closure_env$1,tuple$<ref$<slice2$<u8> >,ref$<slice2$<u8> > > > |
| 1.3% | trixdb_storage::key_codec::PostcardValueCursor::varint_u64 |
| 1.2% | trixdb_ir::expr::arena::ExprRef::eval_ref_ctx |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 98.9% | trixdb_engine::cursor::QueryCursor::next_row |
| 98.9% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::volcano::agg::HashAggregateExec<trixdb_ir::expr::arena::BoundExpr> > |
| 98.9% | trixdb_executor::volcano::agg::impl$2::next_into<trixdb_ir::expr::arena::BoundExpr> |
| 98.9% | trixdb_executor::volcano::agg::HashAggregateExec<trixdb_ir::expr::arena::BoundExpr>::initialize<trixdb_ir::expr::arena::BoundExpr> |
| 98.8% | trixdb_executor::scan::LazyScan::scan_each |
| 98.8% | trixdb_executor::operators::filter::impl$11::drain |
| 98.8% | trixdb_executor::scan::impl$5::drain |
| 98.8% | trixdb_storage::txn::FrozenReadView::scan_visit |
| 98.8% | trixdb_storage::txn::merged_scan_visit |
| 98.8% | trixdb_storage::kv::impl$3::visit |
| 84.9% | trixdb_executor::scan::decode_accepted |
| 40.1% | trixdb_storage::key_codec::decode_row_projected_reuse |
| 39.3% | trixdb_executor::scan::ScanFilter::accepts_row |
| 37.1% | trixdb_ir::expr::arena::BoundExpr::eval |
| 36.5% | trixdb_ir::expr::arena::ExprRef::eval_ctx |
| 17.3% | trixdb_storage::key_codec::decode_v2_column |
| 10.8% | trixdb_storage::key_codec::V2RowView::parse |
| 7.5% | trixdb_ir::expr::coerce::Comparer::between |
| 5.5% | trixdb_ir::expr::coerce::column_domain |
| 5.2% | trixdb_storage::key_codec::PostcardValueCursor::value |

## memory-oracle-secondary_eq

9.97 s of CPU time.

**Self time**

| self | function |
|---|---|
| 14.1% | trixdb_storage::memory_tree::Tree::get |
| 13.5% | vcruntime140.dll!fun_1e490 |
| 11.9% | ntdll.dll!fun_55ad0 |
| 7.6% | RtlFreeHeap |
| 4.0% | trixdb_storage::memory_tree::Tree::scan |
| 3.3% | trixdb_sql::frontend_compiler::direct::eval_residual_and_decode |
| 3.1% | trixdb_rowstore::keyutil::index_key_pk_suffix_slice |
| 1.7% | RtlAllocateHeap |
| 1.5% | trixdb_storage::key_codec::decode_v2_column |
| 1.4% | ntdll.dll!fun_553e1 |
| 1.3% | query_patterns::run_pattern::closure$1 |
| 1.2% | vcruntime140.dll!fun_1c010 |
| 1.1% | trixdb_storage::memory_tree::impl$4::next |
| 1.0% | GetProcessHeap |
| 0.9% | trixdb_engine::rights::FunctionOutput::clear_origin |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 48.2% | trixdb_engine::cursor::QueryCursor::next_row |
| 48.2% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::index_range::IndexRangeExec<trixdb_sql::frontend_compiler::direct::DirectRowDecoder<alloc |
| 46.9% | trixdb_executor::index_range::impl$2::next_into<trixdb_sql::frontend_compiler::direct::DirectRowDecoder<alloc::sync::Arc<trixdb_sql::frontend_compiler::direct:: |
| 46.3% | trixdb_executor::index_range::IndexWalk::advance |
| 46.2% | trixdb_storage::txn::FrozenReadView::scan_visit |
| 46.2% | trixdb_storage::txn::merged_scan_visit |
| 46.2% | trixdb_storage::kv::impl$3::visit |
| 36.7% | trixdb_executor::index_range::impl$0::advance::closure$0 |
| 34.4% | trixdb_engine::session::Session::execute_prepared |
| 33.3% | trixdb_storage::txn::FrozenReadView::get_with |
| 32.9% | trixdb_storage::txn::merged_get_with |
| 32.8% | trixdb_storage::kv::impl$3::get_with |
| 29.6% | trixdb_engine::session::Session::run_admitted |
| 29.0% | trixdb_engine::session::Session::run_compiled |
| 23.9% | trixdb_storage::memory_tree::Tree::get |
| 21.4% | trixdb_engine::execution::StatementEnv::dispatch |
| 20.8% | trixdb_sql::query::impl$1::open |
| 13.3% | trixdb_sql::frontend_compiler::direct::oracle_prepared_plan |
| 8.8% | trixdb_executor::index_range::impl$0::advance::closure$0::closure$0::closure$0 |
| 8.8% | trixdb_executor::index_range::impl$1::refill::closure$0<trixdb_sql::frontend_compiler::direct::DirectRowDecoder<alloc::sync::Arc<trixdb_sql::frontend_compiler:: |

## memory-oracle-top_n_sort

9.93 s of CPU time.

**Self time**

| self | function |
|---|---|
| 17.7% | trixdb_storage::key_codec::decode_row_projected_into |
| 14.3% | trixdb_storage::key_codec::decode_v2_column |
| 11.8% | trixdb_executor::operators::filter::impl$4::next_into |
| 11.3% | trixdb_executor::operators::sort::compare_rows_for_sort |
| 6.4% | trixdb_executor::scan::LazyScan::next_row_into |
| 4.7% | trixdb_storage::kv::impl$3::visit |
| 4.4% | trixdb_executor::scan::impl$2::refill_rows::closure$0 |
| 3.8% | trixdb_rowstore::encode::decode_scanned_row_into |
| 3.6% | trixdb_storage::key_codec::V2RowView::parse |
| 3.0% | trixdb_storage::key_codec::PostcardValueCursor::value |
| 3.0% | trixdb_ir::expr::arena::ExprRef::node |
| 2.7% | trixdb_executor::scan::decode_accepted |
| 1.8% | trixdb_ir::expr::arena::ExprRef::eval_ctx |
| 1.7% | trixdb_storage::key_codec::PostcardValueCursor::varint_u64 |
| 1.6% | trixdb_storage::memory_tree::impl$4::next |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 99.2% | trixdb_engine::cursor::QueryCursor::next_row |
| 99.2% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::LimitExec> |
| 99.2% | trixdb_executor::operators::sort::impl$7::next_into |
| 99.2% | trixdb_executor::operators::filter::impl$4::next_into |
| 68.3% | trixdb_executor::operators::filter::impl$11::next_into |
| 67.1% | trixdb_executor::scan::impl$5::next_into |
| 67.1% | trixdb_executor::scan::LazyScan::next_row_into |
| 60.6% | trixdb_executor::scan::LazyScan::refill_rows |
| 60.4% | trixdb_storage::txn::FrozenReadView::scan_visit |
| 60.4% | trixdb_storage::txn::merged_scan_visit |
| 60.4% | trixdb_storage::kv::impl$3::visit |
| 52.7% | trixdb_executor::scan::impl$2::refill_rows::closure$0 |
| 48.3% | trixdb_executor::scan::decode_accepted |
| 45.5% | trixdb_rowstore::encode::decode_scanned_row_into |
| 41.8% | trixdb_storage::key_codec::decode_row_projected_into |
| 19.0% | trixdb_storage::key_codec::decode_v2_column |
| 13.9% | trixdb_executor::operators::sort::compare_rows_for_sort |
| 4.7% | trixdb_storage::key_codec::PostcardValueCursor::value |
| 3.7% | trixdb_ir::expr::arena::BoundExpr::eval |
| 3.6% | trixdb_storage::key_codec::V2RowView::parse |

## memory-oracle-upsert_commit

9.97 s of CPU time.

**Self time**

| self | function |
|---|---|
| 13.1% | ntdll.dll!fun_55ad0 |
| 10.2% | RtlFreeHeap |
| 9.0% | trixdb_ir::expr::arena::ExprRef::eval_ctx |
| 8.9% | core::iter::adapters::map::impl$2::try_fold<enum2$<core::result::Result<enum2$<trixdb_core::types::Value>,enum2$<trixdb_core::error::DbError> > >,trixdb_ir::exp |
| 6.5% | trixdb_storage::key_codec::decode_v2_column |
| 5.6% | alloc::vec::spec_from_iter::impl$0::from_iter<enum2$<trixdb_core::types::Value>,core::iter::adapters::GenericShunt<core::iter::adapters::map::Map<trixdb_ir::exp |
| 3.5% | core::iter::adapters::cloned::impl$1::fold<core::slice::iter::Iter<enum2$<trixdb_core::types::Value> >,enum2$<trixdb_core::types::Value>,tuple$<>,core::iter::tr |
| 3.0% | vcruntime140.dll!fun_1e490 |
| 2.5% | trixdb_ir::expr::coerce::column_domain |
| 2.4% | trixdb_core::number::Number::try_from_parts<u128> |
| 2.0% | trixdb_executor::scan::scan_table_rows |
| 2.0% | core::iter::adapters::map::impl$2::next<tuple$<alloc::vec::Vec<u8,alloc::alloc::Global>,alloc::vec::Vec<u8,alloc::alloc::Global> >,trixdb_storage::memory_tree:: |
| 2.0% | trixdb_ir::expr::arena::ExprRef::eval_ref_ctx |
| 1.6% | core::iter::adapters::try_process<core::iter::adapters::map::Map<trixdb_ir::expr::arena::ExprIter,trixdb_ir::expr::oracle::eval::closure_env$0>,enum2$<trixdb_co |
| 1.4% | trixdb_storage::key_codec::decode_row_into |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 99.3% | trixdb_engine::session::Session::run_admitted |
| 98.4% | trixdb_engine::session::Session::execute_prepared |
| 98.2% | trixdb_engine::session::Session::run_compiled |
| 97.5% | trixdb_engine::execution::StatementEnv::dispatch |
| 97.5% | trixdb_engine::dml::merge_tracked |
| 49.7% | trixdb_ir::expr::arena::BoundExpr::eval |
| 49.0% | trixdb_ir::expr::arena::ExprRef::eval_ctx |
| 38.4% | trixdb_ir::expr::arena::ExprRef::eval_ref_ctx |
| 34.5% | trixdb_ir::expr::functions::eval_scalar |
| 33.5% | trixdb_ir::expr::oracle::eval |
| 30.5% | trixdb_executor::scan::scan_table_rows |
| 13.1% | trixdb_rowstore::encode::decode_scanned_row |
| 13.0% | trixdb_storage::key_codec::decode_row |
| 13.0% | trixdb_storage::key_codec::decode_row_into |
| 12.8% | trixdb_storage::txn::FrozenReadView::scan |
| 12.8% | trixdb_storage::txn::merged_scan |
| 11.4% | trixdb_storage::kv::impl$3::scan |
| 8.9% | trixdb_ir::expr::oracle::decimal |
| 7.7% | trixdb_core::number::impl$43::from |
| 7.5% | trixdb_core::number::Number::try_from_parts<u128> |
