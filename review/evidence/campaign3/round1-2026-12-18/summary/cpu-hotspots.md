# CPU hotspots (samply)
Sampled call stacks at 4 kHz while one pattern loops for 10 s (prepared statements). Each sample is weighted by the CPU time its thread used since the previous sample, so idle and blocked threads count only while they run; samples under the dataset `load` are dropped. `self` is CPU time in the function itself, `total` with everything it calls, both as a share of the pattern's CPU time. TrixDB frames are named from the build's PDB (`cpu/query_patterns.symbols.json`, written by `symbolize_cpu.py`); inlined callees are attributed to the function they were inlined into.

## file-oracle-insert_100_commit

3.99 s of CPU time.

**Self time**

| self | function |
|---|---|
| 13.2% | NtWaitForAlertByThreadId |
| 9.1% | ntdll.dll!fun_55ad0 |
| 5.9% | RtlFreeHeap |
| 3.6% | vcruntime140.dll!fun_1e490 |
| 3.4% | core::hash::sip::impl$5::write<core::hash::sip::Sip13Rounds> |
| 2.5% | redb::tree_store::btree_base::LeafMutator::update_key_end |
| 2.1% | redb::tree_store::btree_mutator::MutateHelper<ref$<slice2$<u8> >,ref$<slice2$<u8> > >::insert_helper<ref$<slice2$<u8> >,ref$<slice2$<u8> > > |
| 1.9% | core::hash::BuildHasher::hash_one<std::hash::random::RandomState,ref$<usize> > |
| 1.7% | vcruntime140.dll!fun_1c010 |
| 1.6% | redb::tree_store::page_store::cached_file::PagedCachedFile::write |
| 1.5% | core::hash::BuildHasher::hash_one<std::hash::random::RandomState,ref$<tuple$<u64,alloc::vec::Vec<u8,alloc::alloc::Global> > > > |
| 1.3% | redb::tree_store::page_store::cached_file::PagedCachedFile::read |
| 1.2% | trixdb_storage::txn::LockTable::release_all |
| 1.0% | redb::tree_store::btree_base::LeafMutator::update_value_end |
| 1.0% | ntdll.dll!fun_553e1 |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 51.0% | trixdb_storage::txn::run_commit_coordinator_with_shutdown |
| 43.7% | trixdb_storage::txn::CoordinatorState::process_batch_with_txns |
| 43.7% | trixdb_engine::session::Session::run_admitted |
| 39.8% | trixdb_engine::session::Session::execute_prepared |
| 36.2% | trixdb_engine::session::Session::run_compiled |
| 34.1% | trixdb_storage::single_file::impl$6::apply_batch |
| 34.1% | trixdb_storage::single_file::SingleFileRedbKv::apply_group |
| 25.1% | trixdb_engine::execution::StatementEnv::dispatch |
| 24.7% | trixdb_engine::dml::insert_tracked |
| 21.6% | redb::table::Table<ref$<slice2$<u8> >,ref$<slice2$<u8> > >::insert<ref$<slice2$<u8> >,ref$<slice2$<u8> >,ref$<slice2$<u8> >,ref$<slice2$<u8> > > |
| 20.2% | redb::tree_store::btree_mutator::MutateHelper<ref$<slice2$<u8> >,ref$<slice2$<u8> > >::insert_helper<ref$<slice2$<u8> >,ref$<slice2$<u8> > > |
| 12.2% | trixdb_engine::dml::TableWriter::insert |
| 12.2% | trixdb_engine::dml::insert_row_effects_parts |
| 12.1% | redb::transactions::WriteTransaction::commit |
| 10.9% | redb::transactions::WriteTransaction::durable_commit |
| 9.8% | redb::tree_store::page_store::page_manager::TransactionalMemory::commit |
| 8.7% | trixdb_rowstore::mutate::write_row_and_indexes_visible |
| 8.7% | trixdb_rowstore::mutate::write_row_and_indexes_impl |
| 7.6% | redb::tree_store::page_store::cached_file::PagedCachedFile::flush_write_buffer |
| 7.4% | redb::tree_store::page_store::file_backend::windows::impl$1::write |

## file-oracle-insert_commit

2.31 s of CPU time.

**Self time**

| self | function |
|---|---|
| 40.8% | NtWaitForAlertByThreadId |
| 3.6% | NtFlushBuffersFile |
| 2.8% | core::hash::sip::impl$5::write<core::hash::sip::Sip13Rounds> |
| 2.4% | RtlFreeHeap |
| 2.0% | redb::tree_store::btree_mutator::MutateHelper<ref$<slice2$<u8> >,ref$<slice2$<u8> > >::insert_helper<ref$<slice2$<u8> >,ref$<slice2$<u8> > > |
| 1.8% | redb::tree_store::btree_base::LeafMutator::update_key_end |
| 1.7% | ntdll.dll!fun_55ad0 |
| 1.5% | core::hash::BuildHasher::hash_one<std::hash::random::RandomState,ref$<tuple$<u64,alloc::vec::Vec<u8,alloc::alloc::Global> > > > |
| 1.5% | core::hash::BuildHasher::hash_one<std::hash::random::RandomState,ref$<usize> > |
| 1.2% | trixdb_storage::txn::LockTable::release_all |
| 1.1% | redb::tree_store::page_store::cached_file::PagedCachedFile::write |
| 1.1% | redb::tree_store::btree_base::LeafMutator::update_value_end |
| 1.1% | vcruntime140.dll!fun_1e490 |
| 1.0% | trixdb_storage::txn::CoordinatorState::process_batch_with_txns |
| 0.9% | ntoskrnl.exe!fun_249071 |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 69.2% | trixdb_storage::txn::run_commit_coordinator_with_shutdown |
| 49.7% | trixdb_storage::txn::CoordinatorState::process_batch_with_txns |
| 37.7% | trixdb_storage::single_file::impl$6::apply_batch |
| 37.6% | trixdb_storage::single_file::SingleFileRedbKv::apply_group |
| 29.8% | trixdb_engine::session::Session::run_admitted |
| 27.5% | trixdb_engine::session::Session::execute |
| 27.3% | trixdb_engine::session::Session::execute_statement |
| 27.2% | trixdb_engine::session::SessionCore::apply_txn_action |
| 27.2% | trixdb_engine::session::SessionCore::commit_outcome |
| 26.7% | trixdb_storage::txn::CommitWaiter::wait |
| 19.2% | redb::transactions::WriteTransaction::commit |
| 17.9% | redb::table::Table<ref$<slice2$<u8> >,ref$<slice2$<u8> > >::insert<ref$<slice2$<u8> >,ref$<slice2$<u8> >,ref$<slice2$<u8> >,ref$<slice2$<u8> > > |
| 17.6% | redb::transactions::WriteTransaction::durable_commit |
| 16.5% | redb::tree_store::btree_mutator::MutateHelper<ref$<slice2$<u8> >,ref$<slice2$<u8> > >::insert_helper<ref$<slice2$<u8> >,ref$<slice2$<u8> > > |
| 16.4% | redb::tree_store::page_store::page_manager::TransactionalMemory::commit |
| 7.6% | redb::tree_store::page_store::cached_file::PagedCachedFile::flush_write_buffer |
| 7.4% | redb::tree_store::page_store::file_backend::windows::impl$1::write |
| 4.1% | redb::tree_store::btree_base::LeafMutator::insert |
| 3.6% | trixdb_storage::txn::LockTable::release_all |
| 3.6% | redb::tree_store::page_store::cached_file::PagedCachedFile::write |

## memory-mysql-exists_correlated

9.97 s of CPU time.

**Self time**

| self | function |
|---|---|
| 22.4% | vcruntime140.dll!fun_1e490 |
| 20.4% | trixdb_storage::memory_tree::Tree::get |
| 7.8% | trixdb_sql::frontend_compiler::direct::eval_residual_and_decode |
| 5.7% | trixdb_rowstore::keyutil::index_key_pk_suffix_slice |
| 5.3% | RtlFreeHeap |
| 5.2% | trixdb_storage::key_codec::RawV2Row::decode_into |
| 4.8% | ntdll.dll!fun_55ad0 |
| 2.7% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::index_range::IndexRangeExec<trixdb_sql::frontend_compiler::direct::DirectRowDecoder<alloc |
| 2.6% | trixdb_storage::kv::impl$3::get_with |
| 2.4% | trixdb_storage::txn::FrozenReadView::get_with |
| 2.0% | trixdb_storage::key_codec::decode_v2_column |
| 2.0% | trixdb_executor::index_range::impl$1::refill::closure$0<trixdb_sql::frontend_compiler::direct::DirectRowDecoder<alloc::sync::Arc<trixdb_sql::frontend_compiler:: |
| 1.9% | trixdb_storage::key_codec::V2RowView::col_slice |
| 1.9% | trixdb_storage::memory_tree::impl$4::next |
| 1.1% | trixdb_executor::volcano::runtime::RowBuf::with_capacity |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 94.0% | trixdb_engine::cursor::QueryCursor::next_row |
| 93.6% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::index_range::IndexRangeExec<trixdb_sql::frontend_compiler::direct::DirectRowDecoder<alloc |
| 85.9% | trixdb_executor::index_range::impl$2::next_into<trixdb_sql::frontend_compiler::direct::DirectRowDecoder<alloc::sync::Arc<trixdb_sql::frontend_compiler::direct:: |
| 83.4% | trixdb_executor::index_range::IndexWalk::advance |
| 83.4% | trixdb_storage::txn::FrozenReadView::scan_visit |
| 83.3% | trixdb_storage::txn::merged_scan_visit |
| 83.3% | trixdb_storage::kv::impl$3::visit |
| 80.0% | trixdb_executor::index_range::impl$0::advance::closure$0 |
| 73.3% | trixdb_storage::txn::FrozenReadView::get_with |
| 70.9% | trixdb_storage::txn::merged_get_with |
| 70.4% | trixdb_storage::kv::impl$3::get_with |
| 42.4% | trixdb_storage::memory_tree::Tree::get |
| 25.4% | trixdb_executor::index_range::impl$0::advance::closure$0::closure$0::closure$0 |
| 24.7% | trixdb_executor::index_range::impl$1::refill::closure$0<trixdb_sql::frontend_compiler::direct::DirectRowDecoder<alloc::sync::Arc<trixdb_sql::frontend_compiler:: |
| 18.0% | trixdb_sql::frontend_compiler::direct::eval_residual_and_decode |
| 9.5% | trixdb_storage::key_codec::RawV2Row::decode_into |
| 5.8% | trixdb_rowstore::keyutil::index_key_pk_suffix_slice |
| 4.7% | trixdb_executor::volcano::runtime::RowBuf::with_capacity |
| 4.3% | trixdb_sql::frontend_compiler::direct::project_row_vals |
| 2.4% | trixdb_storage::key_codec::decode_v2_column |

## memory-mysql-group_by_status

9.97 s of CPU time.

**Self time**

| self | function |
|---|---|
| 11.6% | ntdll.dll!fun_55ad0 |
| 10.3% | RtlFreeHeap |
| 8.9% | trixdb_storage::key_codec::decode_row_projected_into |
| 7.0% | trixdb_executor::volcano::agg::AggState<trixdb_ir::expr::arena::BoundExpr>::update<trixdb_ir::expr::arena::BoundExpr> |
| 5.8% | trixdb_storage::key_codec::decode_v2_column |
| 5.8% | trixdb_executor::volcano::agg::impl$0::initialize::closure$5<trixdb_ir::expr::arena::BoundExpr> |
| 3.5% | vcruntime140.dll!fun_1e490 |
| 3.4% | trixdb_rowstore::encode::decode_scanned_row_into |
| 2.7% | trixdb_storage::kv::impl$3::visit |
| 2.7% | alloc::vec::Vec<u8,alloc::alloc::Global>::extend_desugared<u8,alloc::alloc::Global,core::iter::adapters::flatten::FlatMap<core::iter::adapters::filter::Filter<c |
| 2.5% | trixdb_storage::key_codec::V2RowView::parse |
| 2.4% | core::iter::adapters::map::impl$2::try_fold<enum2$<core::result::Result<enum2$<trixdb_core::types::Value>,enum2$<trixdb_core::error::DbError> > >,core::iter::ad |
| 2.1% | trixdb_core::numeric::opaque_key_hash |
| 2.0% | core::hash::sip::impl$5::write<core::hash::sip::Sip13Rounds> |
| 1.9% | trixdb_core::number::Number::canonical |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 99.4% | trixdb_engine::cursor::QueryCursor::next_row |
| 99.4% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExec> |
| 99.4% | trixdb_executor::operators::filter::impl$4::next_into |
| 99.4% | trixdb_executor::operators::sort::impl$7::next_into |
| 99.3% | trixdb_executor::volcano::agg::impl$2::next_into<trixdb_ir::expr::arena::BoundExpr> |
| 99.3% | trixdb_executor::volcano::agg::HashAggregateExec<trixdb_ir::expr::arena::BoundExpr>::initialize<trixdb_ir::expr::arena::BoundExpr> |
| 99.3% | trixdb_executor::scan::impl$5::drain |
| 99.3% | trixdb_executor::scan::LazyScan::scan_each |
| 99.2% | trixdb_storage::txn::FrozenReadView::scan_visit |
| 99.2% | trixdb_storage::txn::merged_scan_visit |
| 99.2% | trixdb_storage::kv::impl$3::visit |
| 60.8% | trixdb_executor::volcano::agg::impl$0::initialize::closure$5<trixdb_ir::expr::arena::BoundExpr> |
| 33.0% | trixdb_executor::scan::decode_accepted |
| 31.8% | trixdb_rowstore::encode::decode_scanned_row_into |
| 28.4% | trixdb_storage::key_codec::decode_row_projected_into |
| 19.4% | trixdb_executor::volcano::agg::AggState<trixdb_ir::expr::arena::BoundExpr>::update<trixdb_ir::expr::arena::BoundExpr> |
| 13.4% | trixdb_storage::key_codec::decode_v2_column |
| 12.3% | trixdb_ir::mysql::aggregate::Accumulator::update |
| 8.8% | trixdb_core::collation::CollationId::group_key |
| 8.6% | trixdb_core::collation::Collation::key |

## memory-mysql-in_list_10

9.97 s of CPU time.

**Self time**

| self | function |
|---|---|
| 16.2% | ntdll.dll!fun_55ad0 |
| 10.6% | RtlFreeHeap |
| 6.6% | vcruntime140.dll!fun_1e490 |
| 4.8% | trixdb_storage::memory_tree::Tree::get |
| 4.5% | trixdb_ir::expr::arena::ExprRef::eval_ctx |
| 3.4% | trixdb_ir::expr::arena::ExprRef::node |
| 2.2% | vcruntime140.dll!fun_1c010 |
| 2.1% | RtlAllocateHeap |
| 1.7% | ntdll.dll!fun_553e1 |
| 1.5% | trixdb_storage::key_codec::decode_row_projected_reuse |
| 1.4% | trixdb_ir::expr::arena::BoundExpr::into_nodes |
| 1.3% | GetProcessHeap |
| 1.2% | psm::stack_pointer |
| 0.9% | trixdb_storage::key_codec::decode_row_v2_complement_into |
| 0.8% | trixdb_ir::expr::arena::ExprRef::to_expr |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 72.1% | trixdb_engine::session::Session::execute_prepared |
| 70.1% | trixdb_engine::session::Session::run_admitted |
| 69.9% | trixdb_engine::session::Session::run_compiled |
| 61.8% | trixdb_engine::execution::StatementEnv::dispatch |
| 61.3% | trixdb_sql::query::impl$2::open |
| 32.0% | trixdb_sql::frontend_compiler::program::QueryProgram::compile_body |
| 27.9% | trixdb_sql::frontend_compiler::bind::bind_query_typed |
| 24.7% | trixdb_sql::frontend_compiler::program::QueryProgram::open |
| 24.7% | trixdb_sql::frontend_compiler::bind::bind_select |
| 24.4% | trixdb_engine::cursor::QueryCursor::next_row |
| 24.4% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExec> |
| 23.6% | trixdb_executor::operators::filter::impl$4::next_into |
| 23.6% | trixdb_executor::scan::impl$5::next_into |
| 23.6% | trixdb_executor::scan::LazyScan::next_row_into |
| 22.8% | trixdb_executor::scan::LazyScan::begin_partition |
| 21.8% | trixdb_storage::txn::FrozenReadView::get_with |
| 21.6% | trixdb_storage::txn::merged_get_with |
| 21.6% | trixdb_storage::kv::impl$3::get_with |
| 20.3% | trixdb_sql::frontend_compiler::bind::bind_table_with_joins |
| 19.9% | trixdb_sql::frontend_compiler::program::QueryProgram::lower |

## memory-mysql-insert_100_commit

3.30 s of CPU time.

**Self time**

| self | function |
|---|---|
| 24.4% | ntdll.dll!fun_55ad0 |
| 14.5% | RtlFreeHeap |
| 5.4% | vcruntime140.dll!fun_1e490 |
| 2.9% | vcruntime140.dll!fun_1c010 |
| 2.6% | RtlAllocateHeap |
| 2.4% | core::hash::BuildHasher::hash_one<std::hash::random::RandomState,ref$<tuple$<u64,alloc::vec::Vec<u8,alloc::alloc::Global> > > > |
| 2.1% | ntdll.dll!fun_553e1 |
| 2.0% | trixdb_storage::memory_tree::insert_recursive |
| 1.8% | core::hash::sip::impl$5::write<core::hash::sip::Sip13Rounds> |
| 1.8% | alloc::collections::btree::map::impl$0::drop<u64,alloc::collections::btree::map::BTreeMap<alloc::vec::Vec<u8,alloc::alloc::Global>,enum2$<trixdb_storage::kv::Wr |
| 1.7% | alloc::collections::btree::map::impl$2::clone::clone_subtree<alloc::vec::Vec<u8,alloc::alloc::Global>,enum2$<trixdb_storage::kv::WriteOp>,alloc::alloc::Global> |
| 1.5% | GetProcessHeap |
| 1.4% | ntdll.dll!fun_5559e |
| 1.0% | std::sys::alloc::windows::process_heap_alloc |
| 1.0% | g07::alloc::impl$1::dealloc |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 91.6% | trixdb_engine::session::Session::run_admitted |
| 82.5% | trixdb_engine::session::Session::execute_prepared |
| 77.9% | trixdb_engine::session::Session::run_compiled |
| 62.6% | trixdb_engine::execution::StatementEnv::dispatch |
| 48.5% | trixdb_engine::dml::insert_tracked |
| 33.1% | trixdb_engine::dml::TableWriter::insert |
| 33.1% | trixdb_engine::dml::insert_row_effects_parts |
| 28.6% | trixdb_rowstore::mutate::write_row_and_indexes_visible |
| 28.6% | trixdb_rowstore::mutate::write_row_and_indexes_impl |
| 24.7% | trixdb_storage::txn::Transaction::put |
| 13.4% | trixdb_engine::session::Session::execute |
| 13.3% | trixdb_engine::session::Session::execute_statement |
| 13.3% | trixdb_engine::session::SessionCore::apply_txn_action |
| 13.2% | trixdb_engine::session::SessionCore::commit_outcome |
| 13.1% | trixdb_storage::txn::Transaction::submit_commit |
| 12.9% | trixdb_storage::txn::CoordinatorState::process_batch_with_txns |
| 10.8% | trixdb_engine::triggers::StatementFunctionService::finish |
| 10.7% | trixdb_storage::txn::Transaction::merge_branch |
| 6.2% | trixdb_storage::txn::Transaction::lock_key |
| 5.9% | trixdb_storage::kv::impl$4::apply_batch |

## memory-mysql-insert_commit

9.98 s of CPU time.

**Self time**

| self | function |
|---|---|
| 18.2% | ntdll.dll!fun_55ad0 |
| 11.2% | RtlFreeHeap |
| 3.7% | vcruntime140.dll!fun_1e490 |
| 2.4% | vcruntime140.dll!fun_1c010 |
| 2.2% | core::hash::sip::impl$5::write<core::hash::sip::Sip13Rounds> |
| 2.0% | core::hash::BuildHasher::hash_one<std::hash::random::RandomState,ref$<tuple$<u64,alloc::vec::Vec<u8,alloc::alloc::Global> > > > |
| 2.0% | RtlAllocateHeap |
| 1.9% | trixdb_storage::memory_tree::insert_recursive |
| 1.8% | ntdll.dll!fun_553e1 |
| 1.5% | trixdb_engine::rights::FunctionOutput::clear_origin |
| 1.4% | trixdb_engine::session::Session::run_compiled |
| 1.3% | GetProcessHeap |
| 1.2% | trixdb_storage::txn::CoordinatorState::process_batch_with_txns |
| 1.0% | RtlQueryPerformanceCounter |
| 0.9% | trixdb_storage::txn::LockTable::acquire_impl |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 89.9% | trixdb_engine::session::Session::run_admitted |
| 74.6% | trixdb_engine::session::Session::execute_prepared |
| 67.0% | trixdb_engine::session::Session::run_compiled |
| 46.2% | trixdb_engine::execution::StatementEnv::dispatch |
| 24.3% | trixdb_engine::session::Session::execute |
| 22.6% | trixdb_engine::session::Session::execute_statement |
| 21.2% | trixdb_engine::session::SessionCore::apply_txn_action |
| 21.0% | trixdb_engine::session::SessionCore::commit_outcome |
| 20.0% | trixdb_engine::dml::insert_tracked |
| 20.0% | trixdb_engine::dml::delete_tracked |
| 19.1% | trixdb_storage::txn::Transaction::submit_commit |
| 16.7% | trixdb_storage::txn::CoordinatorState::process_batch_with_txns |
| 6.7% | trixdb_compiler_port::frame::Frame::expr |
| 6.3% | trixdb_engine::dml::TableWriter::insert |
| 6.3% | trixdb_engine::dml::insert_row_effects_parts |
| 6.0% | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > |
| 5.5% | trixdb_storage::txn::LockTable::acquire_impl |
| 5.3% | trixdb_storage::txn::Transaction::lock_key |
| 4.7% | trixdb_engine::dml::TableWriter::delete |
| 4.7% | trixdb_storage::kv::impl$4::apply_batch |

## memory-mysql-join_group_region

10.02 s of CPU time.

**Self time**

| self | function |
|---|---|
| 15.1% | vcruntime140.dll!fun_1e490 |
| 14.1% | trixdb_storage::memory_tree::Tree::get |
| 13.9% | ntdll.dll!fun_55ad0 |
| 7.2% | RtlFreeHeap |
| 3.3% | trixdb_storage::key_codec::decode_row_projected_into |
| 3.0% | core::iter::adapters::cloned::impl$1::fold<core::slice::iter::Iter<enum2$<trixdb_core::types::Value> >,enum2$<trixdb_core::types::Value>,tuple$<>,core::iter::tr |
| 2.1% | core::iter::adapters::map::impl$2::try_fold<enum2$<core::result::Result<enum2$<trixdb_core::types::Value>,enum2$<trixdb_core::error::DbError> > >,core::iter::ad |
| 1.9% | ntdll.dll!fun_553e1 |
| 1.9% | core::iter::adapters::map::impl$2::fold<enum2$<trixdb_core::types::Value>,core::slice::iter::Iter<usize>,trixdb_executor::statistics::gather::closure$1::closure |
| 1.8% | trixdb_storage::memory_tree::Tree::scan |
| 1.7% | enum2$<trixdb_core::domain::Domain>::eq_grouped |
| 1.5% | trixdb_storage::key_codec::decode_v2_column |
| 1.2% | trixdb_executor::volcano::agg::impl$0::initialize::closure$5<trixdb_ir::expr::arena::BoundExpr> |
| 1.2% | RtlAllocateHeap |
| 1.2% | trixdb_rowstore::encode::decode_scanned_row_into |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 99.6% | trixdb_executor::operators::filter::impl$4::next_into |
| 99.6% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExec> |
| 99.6% | trixdb_engine::cursor::QueryCursor::next_row |
| 99.6% | trixdb_executor::operators::sort::impl$7::next_into |
| 99.6% | trixdb_executor::volcano::agg::HashAggregateExec<trixdb_ir::expr::arena::BoundExpr>::initialize<trixdb_ir::expr::arena::BoundExpr> |
| 99.6% | trixdb_executor::volcano::agg::impl$2::next_into<trixdb_ir::expr::arena::BoundExpr> |
| 99.6% | trixdb_executor::volcano::runtime::Executor::drain<trixdb_executor::volcano::join::IndexedNestedLoopExec<trixdb_ir::expr::arena::BoundExpr> > |
| 85.7% | trixdb_executor::volcano::join::impl$5::next_into<trixdb_ir::expr::arena::BoundExpr> |
| 60.0% | trixdb_executor::inl::impl$0::next_row |
| 59.2% | trixdb_executor::scan::LazyScan::next_row |
| 58.1% | trixdb_executor::scan::LazyScan::refill_index_probe |
| 37.9% | trixdb_storage::txn::FrozenReadView::get_with |
| 37.5% | trixdb_storage::txn::merged_get_with |
| 37.3% | trixdb_storage::kv::impl$3::get_with |
| 26.9% | trixdb_storage::memory_tree::Tree::get |
| 13.9% | trixdb_executor::volcano::agg::impl$0::initialize::closure$5<trixdb_ir::expr::arena::BoundExpr> |
| 11.9% | trixdb_storage::txn::FrozenReadView::scan_visit |
| 11.9% | trixdb_storage::txn::merged_scan_visit |
| 11.8% | trixdb_storage::kv::impl$3::visit |
| 11.8% | trixdb_executor::volcano::join::IndexedNestedLoopExec<trixdb_ir::expr::arena::BoundExpr>::key_matches_in<trixdb_ir::expr::arena::BoundExpr> |

## memory-mysql-left_join_3

9.97 s of CPU time.

**Self time**

| self | function |
|---|---|
| 18.7% | ntdll.dll!fun_55ad0 |
| 10.7% | trixdb_storage::memory_tree::Tree::scan |
| 10.3% | RtlFreeHeap |
| 7.8% | vcruntime140.dll!fun_1e490 |
| 2.6% | core::iter::adapters::cloned::impl$1::fold<core::slice::iter::Iter<enum2$<trixdb_core::types::Value> >,enum2$<trixdb_core::types::Value>,tuple$<>,core::iter::tr |
| 2.5% | vcruntime140.dll!fun_1c010 |
| 2.1% | RtlAllocateHeap |
| 1.9% | ntdll.dll!fun_553e1 |
| 1.8% | trixdb_storage::key_codec::decode_row_projected_into |
| 1.6% | trixdb_storage::memory_tree::Tree::get |
| 1.5% | core::iter::adapters::map::impl$2::fold<enum2$<trixdb_core::types::Value>,core::slice::iter::Iter<usize>,trixdb_executor::statistics::gather::closure$1::closure |
| 1.4% | enum2$<trixdb_core::domain::Domain>::eq_grouped |
| 1.4% | GetProcessHeap |
| 1.3% | core::iter::adapters::map::impl$2::try_fold<enum2$<core::result::Result<enum2$<trixdb_core::types::Value>,enum2$<trixdb_core::error::DbError> > >,core::iter::ad |
| 1.2% | trixdb_storage::key_codec::decode_v2_column |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 69.8% | trixdb_engine::cursor::QueryCursor::next_row |
| 69.7% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExec> |
| 69.1% | trixdb_executor::operators::filter::impl$4::next_into |
| 68.9% | trixdb_executor::volcano::join::impl$5::next_into<trixdb_ir::expr::arena::BoundExpr> |
| 37.6% | trixdb_executor::inl::impl$0::next_row |
| 36.9% | trixdb_executor::scan::LazyScan::next_row |
| 29.7% | trixdb_storage::txn::FrozenReadView::scan_visit |
| 29.5% | trixdb_storage::txn::merged_scan_visit |
| 29.5% | trixdb_storage::kv::impl$3::visit |
| 25.4% | trixdb_executor::volcano::join::IndexedNestedLoopExec<trixdb_ir::expr::arena::BoundExpr>::refill_chunk<trixdb_ir::expr::arena::BoundExpr> |
| 24.8% | trixdb_engine::session::Session::execute_prepared |
| 24.3% | trixdb_executor::scan::LazyScan::refill_rows |
| 22.8% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::volcano::join::IndexedNestedLoopExec<trixdb_ir::expr::arena::BoundExpr> > |
| 22.5% | trixdb_engine::session::Session::run_admitted |
| 22.3% | trixdb_engine::session::Session::run_compiled |
| 18.7% | trixdb_storage::memory_tree::Tree::scan |
| 13.9% | trixdb_engine::execution::StatementEnv::dispatch |
| 13.3% | trixdb_sql::query::impl$2::open |
| 12.6% | trixdb_sql::frontend_compiler::program::QueryProgram::open |
| 10.9% | trixdb_executor::scan::LazyScan::refill_index_probe |

## memory-mysql-lob_read_100k

9.97 s of CPU time.

**Self time**

| self | function |
|---|---|
| 56.2% | query_patterns::run_pattern::closure$1 |
| 10.7% | core::str::converts::from_utf8 |
| 4.5% | vcruntime140.dll!fun_1bc50 |
| 3.9% | ntdll.dll!fun_a7ac |
| 3.6% | ntdll.dll!fun_55ad0 |
| 2.2% | RtlFreeHeap |
| 1.5% | ntdll.dll!fun_7210 |
| 1.3% | vcruntime140.dll!fun_1e490 |
| 0.8% | trixdb_engine::rights::FunctionOutput::clear_origin |
| 0.7% | trixdb_engine::session::Session::run_compiled |
| 0.6% | trixdb_storage::memory_tree::Tree::get |
| 0.6% | vcruntime140.dll!fun_1c010 |
| 0.5% | GetProcessHeap |
| 0.5% | RtlAllocateHeap |
| 0.4% | trixdb_catalog::catalog::Catalog::pin |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 38.2% | trixdb_engine::session::Session::execute_prepared |
| 34.0% | trixdb_engine::session::Session::run_admitted |
| 33.4% | trixdb_engine::session::Session::run_compiled |
| 21.4% | trixdb_engine::execution::StatementEnv::dispatch |
| 21.1% | trixdb_sql::query::impl$2::open |
| 20.1% | trixdb_sql::frontend_compiler::direct::execute_txn |
| 20.1% | trixdb_sql::frontend_compiler::direct::try_execute_direct_point |
| 18.8% | trixdb_executor::read_row_bytes_with |
| 18.8% | trixdb_storage::txn::Transaction::get_with |
| 18.7% | trixdb_storage::txn::merged_get_with |
| 18.7% | trixdb_storage::kv::impl$3::get_with |
| 17.5% | trixdb_sql::frontend_compiler::direct::eval_residual_and_decode |
| 17.3% | trixdb_storage::key_codec::RawV2Row::decode_into |
| 17.1% | trixdb_storage::key_codec::decode_v2_column |
| 17.1% | trixdb_storage::key_codec::PostcardValueCursor::value |
| 3.1% | trixdb_engine::session::Session::authorize |
| 2.7% | trixdb_engine::session::Session::read_committed_snapshot |
| 2.2% | trixdb_engine::session::Session::settle |
| 1.9% | trixdb_engine::session::Session::validate_handle_generation |
| 1.7% | trixdb_engine::prepared::object_version_matches |

## memory-mysql-lob_write_100k

10.00 s of CPU time.

**Self time**

| self | function |
|---|---|
| 38.2% | vcruntime140.dll!fun_1bc50 |
| 12.9% | ntdll.dll!fun_7210 |
| 5.8% | core::str::converts::from_utf8 |
| 5.3% | ntdll.dll!fun_55ad0 |
| 5.0% | core::str::count::do_count_chars |
| 4.9% | ntdll.dll!fun_a7ac |
| 2.9% | RtlFreeHeap |
| 2.1% | ntdll.dll!fun_8640 |
| 1.5% | trixdb_core::collation::charset::CharsetId::byte_len |
| 1.3% | vcruntime140.dll!fun_1e490 |
| 0.6% | ntdll.dll!fun_9609c |
| 0.6% | trixdb_engine::rights::FunctionOutput::clear_origin |
| 0.5% | vcruntime140.dll!fun_1c010 |
| 0.5% | RtlAllocateHeap |
| 0.5% | trixdb_storage::memory_tree::insert_recursive |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 96.3% | trixdb_engine::session::Session::run_admitted |
| 85.3% | trixdb_engine::session::Session::execute_prepared |
| 83.7% | trixdb_engine::session::Session::run_compiled |
| 79.5% | trixdb_engine::execution::StatementEnv::dispatch |
| 78.1% | trixdb_engine::dml::update_tracked |
| 21.6% | trixdb_core::types::impl$37::clone |
| 13.5% | trixdb_executor::scan::scan_table_rows |
| 13.3% | trixdb_engine::session::Session::execute |
| 13.3% | trixdb_executor::scan::point_row |
| 13.1% | trixdb_storage::txn::FrozenReadView::get_with |
| 13.0% | trixdb_storage::txn::merged_get_with |
| 13.0% | trixdb_storage::kv::impl$3::get_with |
| 12.6% | trixdb_engine::session::Session::execute_statement |
| 12.4% | trixdb_executor::scan::scan_index_range::closure$0::closure$0::closure$0 |
| 12.4% | trixdb_storage::key_codec::decode_row |
| 12.4% | trixdb_rowstore::encode::decode_scanned_row |
| 12.4% | trixdb_storage::key_codec::decode_row_into |
| 12.3% | trixdb_storage::key_codec::decode_v2_column |
| 12.2% | trixdb_storage::key_codec::PostcardValueCursor::value |
| 12.1% | trixdb_engine::session::SessionCore::apply_txn_action |

## memory-mysql-pk_point

9.99 s of CPU time.

**Self time**

| self | function |
|---|---|
| 15.5% | ntdll.dll!fun_55ad0 |
| 10.5% | RtlFreeHeap |
| 5.5% | vcruntime140.dll!fun_1e490 |
| 3.6% | trixdb_storage::memory_tree::Tree::get |
| 3.5% | trixdb_engine::session::Session::run_compiled |
| 2.7% | vcruntime140.dll!fun_1c010 |
| 2.1% | RtlAllocateHeap |
| 1.8% | trixdb_catalog::catalog::Catalog::pin |
| 1.7% | ntdll.dll!fun_553e1 |
| 1.4% | GetProcessHeap |
| 1.2% | trixdb_engine::rights::FunctionOutput::clear_origin |
| 1.2% | trixdb_storage::key_codec::decode_v2_column |
| 1.1% | trixdb_engine::variables::find |
| 1.1% | std::sys::alloc::windows::process_heap_alloc |
| 0.9% | trixdb_sql::frontend_compiler::ReadContext::of_query |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 95.2% | trixdb_engine::session::Session::execute_prepared |
| 82.9% | trixdb_engine::session::Session::run_admitted |
| 81.4% | trixdb_engine::session::Session::run_compiled |
| 27.0% | trixdb_engine::execution::StatementEnv::dispatch |
| 25.6% | trixdb_sql::query::impl$2::open |
| 21.2% | trixdb_sql::frontend_compiler::direct::execute_txn |
| 21.1% | trixdb_sql::frontend_compiler::direct::try_execute_direct_point |
| 13.7% | trixdb_engine::session::Session::settle |
| 12.9% | trixdb_executor::read_row_bytes_with |
| 12.8% | trixdb_storage::txn::Transaction::get_with |
| 12.6% | trixdb_storage::txn::merged_get_with |
| 12.6% | trixdb_storage::kv::impl$3::get_with |
| 11.5% | trixdb_engine::session::Session::authorize |
| 10.7% | trixdb_engine::session::SessionCore::commit_outcome |
| 9.8% | trixdb_engine::session::Session::read_committed_snapshot |
| 7.4% | trixdb_storage::memory_tree::Tree::get |
| 6.6% | trixdb_storage::txn::Transaction::commit_with |
| 5.9% | trixdb_engine::session::Session::validate_handle_generation |
| 5.8% | trixdb_engine::config::LanguageState::capture_runtime_frame |
| 5.7% | trixdb_engine::prepared::object_version_matches |

## memory-mysql-pk_range_100

9.97 s of CPU time.

**Self time**

| self | function |
|---|---|
| 9.4% | trixdb_executor::operators::filter::impl$4::next_into |
| 9.0% | ntdll.dll!fun_55ad0 |
| 8.7% | trixdb_executor::scan::decode_accepted |
| 8.6% | trixdb_storage::key_codec::decode_v2_column |
| 7.1% | RtlFreeHeap |
| 4.1% | trixdb_storage::key_codec::V2RowView::parse |
| 3.6% | query_patterns::run_pattern::closure$1 |
| 3.2% | trixdb_storage::key_codec::V2RowView::col_slice |
| 2.8% | trixdb_storage::key_codec::RawV2Row::decode_into |
| 2.6% | trixdb_executor::scan::impl$2::refill_rows::closure$0 |
| 2.6% | trixdb_executor::scan::LazyScan::next_row_into |
| 2.4% | vcruntime140.dll!fun_1e490 |
| 2.1% | trixdb_storage::memory_tree::Tree::scan |
| 2.0% | trixdb_storage::kv::impl$3::visit |
| 2.0% | trixdb_storage::key_codec::PostcardValueCursor::varint_u64 |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 70.4% | trixdb_engine::cursor::QueryCursor::next_row |
| 69.9% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExec> |
| 64.4% | trixdb_executor::operators::filter::impl$4::next_into |
| 53.0% | trixdb_executor::scan::impl$5::next_into |
| 52.9% | trixdb_executor::scan::LazyScan::next_row_into |
| 49.2% | trixdb_executor::scan::LazyScan::refill_rows |
| 48.3% | trixdb_storage::txn::FrozenReadView::scan_visit |
| 48.2% | trixdb_storage::txn::merged_scan_visit |
| 48.2% | trixdb_storage::kv::impl$3::visit |
| 40.0% | trixdb_executor::scan::impl$2::refill_rows::closure$0 |
| 36.6% | trixdb_executor::scan::decode_accepted |
| 19.8% | trixdb_storage::key_codec::RawV2Row::decode_into |
| 19.1% | trixdb_engine::session::Session::execute_prepared |
| 17.4% | trixdb_engine::session::Session::run_admitted |
| 17.2% | trixdb_engine::session::Session::run_compiled |
| 11.4% | trixdb_storage::key_codec::decode_v2_column |
| 11.1% | trixdb_engine::execution::StatementEnv::dispatch |
| 10.6% | trixdb_sql::query::impl$2::open |
| 10.1% | trixdb_sql::frontend_compiler::program::QueryProgram::open |
| 6.7% | trixdb_sql::frontend_compiler::program::QueryProgram::lower |

## memory-mysql-scalar_subquery

9.97 s of CPU time.

**Self time**

| self | function |
|---|---|
| 14.3% | trixdb_storage::memory_tree::Tree::get |
| 14.1% | ntdll.dll!fun_55ad0 |
| 13.3% | vcruntime140.dll!fun_1e490 |
| 8.6% | RtlFreeHeap |
| 4.5% | trixdb_executor::scan::decode_accepted |
| 2.9% | trixdb_rowstore::keyutil::index_key_pk_suffix |
| 2.4% | vcruntime140.dll!fun_1c010 |
| 2.3% | trixdb_storage::memory_tree::Tree::scan |
| 1.8% | RtlAllocateHeap |
| 1.6% | trixdb_ir::expr::arena::ExprRef::node |
| 1.2% | ntdll.dll!fun_553e1 |
| 1.1% | trixdb_storage::key_codec::decode_v2_column |
| 1.0% | GetProcessHeap |
| 0.9% | trixdb_storage::memory_tree::impl$4::next |
| 0.8% | ntdll.dll!fun_5559e |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 94.3% | trixdb_engine::cursor::QueryCursor::next_row |
| 94.2% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExec> |
| 93.9% | trixdb_executor::operators::filter::impl$4::next_into |
| 90.9% | trixdb_ir::expr::arena::BoundExpr::eval |
| 90.8% | trixdb_ir::expr::arena::ExprRef::eval_ctx |
| 90.6% | trixdb_executor::operators::filter::impl$6::eval_slot |
| 90.5% | trixdb_sql::subquery_runner::impl$2::scalar |
| 55.5% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::volcano::agg::HashAggregateExec<trixdb_ir::expr::arena::BoundExpr> > |
| 55.0% | trixdb_executor::volcano::agg::impl$2::next_into<trixdb_ir::expr::arena::BoundExpr> |
| 54.9% | trixdb_executor::volcano::agg::HashAggregateExec<trixdb_ir::expr::arena::BoundExpr>::initialize<trixdb_ir::expr::arena::BoundExpr> |
| 50.8% | trixdb_storage::txn::FrozenReadView::scan_visit |
| 50.8% | trixdb_storage::txn::merged_scan_visit |
| 50.8% | trixdb_storage::kv::impl$3::visit |
| 50.0% | trixdb_executor::scan::impl$5::drain |
| 49.9% | trixdb_executor::scan::LazyScan::scan_each |
| 42.5% | trixdb_executor::scan::impl$2::scan_each_inner::closure$2 |
| 33.5% | trixdb_storage::txn::FrozenReadView::get_with |
| 33.4% | trixdb_storage::txn::merged_get_with |
| 33.3% | trixdb_storage::kv::impl$3::get_with |
| 29.7% | trixdb_sql::frontend_compiler::program::QueryProgram::open |

## memory-mysql-scan_filter

9.96 s of CPU time.

**Self time**

| self | function |
|---|---|
| 36.1% | trixdb_executor::scan::decode_accepted |
| 14.2% | trixdb_storage::kv::impl$3::visit |
| 12.5% | trixdb_storage::key_codec::V2RowView::parse |
| 9.3% | trixdb_storage::memory_tree::impl$4::next |
| 4.1% | core::ops::function::FnOnce::call_once<trixdb_executor::scan::impl$2::scan_each_inner::closure_env$1,tuple$<ref$<slice2$<u8> >,ref$<slice2$<u8> > > > |
| 3.6% | trixdb_storage::key_codec::RawV2Row::decode_into |
| 2.9% | vcruntime140.dll!fun_1e490 |
| 2.6% | trixdb_storage::key_codec::V2RowView::col_slice |
| 2.1% | trixdb_storage::key_codec::RawV2Row::read_zigzag_tag |
| 1.5% | trixdb_executor::volcano::agg::AggState<trixdb_ir::expr::arena::BoundExpr>::update<trixdb_ir::expr::arena::BoundExpr> |
| 1.2% | trixdb_ir::mysql::aggregate::Accumulator::update |
| 1.1% | trixdb_core::number::Number::try_from_parts<u128> |
| 1.1% | trixdb_storage::key_codec::decode_v2_column |
| 1.0% | trixdb_storage::key_codec::PostcardValueCursor::varint_u64 |
| 1.0% | trixdb_core::number::Number::canonical |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 98.7% | trixdb_engine::cursor::QueryCursor::next_row |
| 98.7% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::volcano::agg::HashAggregateExec<trixdb_ir::expr::arena::BoundExpr> > |
| 98.7% | trixdb_executor::volcano::agg::HashAggregateExec<trixdb_ir::expr::arena::BoundExpr>::initialize<trixdb_ir::expr::arena::BoundExpr> |
| 98.7% | trixdb_executor::volcano::agg::impl$2::next_into<trixdb_ir::expr::arena::BoundExpr> |
| 98.6% | trixdb_executor::scan::impl$5::drain |
| 98.6% | trixdb_executor::scan::LazyScan::scan_each |
| 98.5% | trixdb_storage::txn::FrozenReadView::scan_visit |
| 98.5% | trixdb_storage::txn::merged_scan_visit |
| 98.5% | trixdb_storage::kv::impl$3::visit |
| 59.8% | trixdb_executor::scan::decode_accepted |
| 12.5% | trixdb_storage::key_codec::V2RowView::parse |
| 10.7% | trixdb_storage::memory_tree::impl$4::next |
| 9.1% | trixdb_executor::volcano::agg::impl$0::initialize::closure$1<trixdb_ir::expr::arena::BoundExpr> |
| 8.4% | trixdb_executor::volcano::agg::AggState<trixdb_ir::expr::arena::BoundExpr>::update<trixdb_ir::expr::arena::BoundExpr> |
| 6.9% | trixdb_ir::mysql::aggregate::Accumulator::update |
| 5.8% | trixdb_storage::key_codec::RawV2Row::read_zigzag_tag |
| 5.4% | trixdb_storage::key_codec::RawV2Row::decode_into |
| 4.2% | trixdb_core::number::impl$43::from |
| 4.1% | trixdb_core::number::Number::try_from_parts<u128> |
| 2.6% | trixdb_storage::key_codec::V2RowView::col_slice |

## memory-mysql-secondary_eq

9.97 s of CPU time.

**Self time**

| self | function |
|---|---|
| 16.6% | vcruntime140.dll!fun_1e490 |
| 12.8% | trixdb_storage::memory_tree::Tree::get |
| 10.2% | ntdll.dll!fun_55ad0 |
| 7.0% | RtlFreeHeap |
| 4.4% | trixdb_storage::memory_tree::Tree::scan |
| 3.7% | trixdb_sql::frontend_compiler::direct::eval_residual_and_decode |
| 3.7% | trixdb_rowstore::keyutil::index_key_pk_suffix_slice |
| 1.9% | trixdb_storage::key_codec::decode_v2_column |
| 1.3% | trixdb_engine::rights::FunctionOutput::clear_origin |
| 1.3% | RtlAllocateHeap |
| 1.3% | vcruntime140.dll!fun_1c010 |
| 1.3% | trixdb_engine::session::Session::run_compiled |
| 1.1% | trixdb_storage::memory_tree::impl$4::next |
| 1.1% | ntdll.dll!fun_553e1 |
| 1.0% | GetProcessHeap |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 54.1% | trixdb_engine::cursor::QueryCursor::next_row |
| 54.0% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::index_range::IndexRangeExec<trixdb_sql::frontend_compiler::direct::DirectRowDecoder<alloc |
| 52.2% | trixdb_executor::index_range::impl$2::next_into<trixdb_sql::frontend_compiler::direct::DirectRowDecoder<alloc::sync::Arc<trixdb_sql::frontend_compiler::direct:: |
| 51.4% | trixdb_executor::index_range::IndexWalk::advance |
| 51.4% | trixdb_storage::txn::FrozenReadView::scan_visit |
| 51.3% | trixdb_storage::txn::merged_scan_visit |
| 51.2% | trixdb_storage::kv::impl$3::visit |
| 40.0% | trixdb_engine::session::Session::execute_prepared |
| 39.9% | trixdb_executor::index_range::impl$0::advance::closure$0 |
| 36.0% | trixdb_storage::txn::FrozenReadView::get_with |
| 35.5% | trixdb_storage::txn::merged_get_with |
| 35.5% | trixdb_storage::kv::impl$3::get_with |
| 33.6% | trixdb_engine::session::Session::run_admitted |
| 32.8% | trixdb_engine::session::Session::run_compiled |
| 24.5% | trixdb_storage::memory_tree::Tree::get |
| 10.8% | trixdb_executor::index_range::impl$0::advance::closure$0::closure$0::closure$0 |
| 10.7% | trixdb_executor::index_range::impl$1::refill::closure$0<trixdb_sql::frontend_compiler::direct::DirectRowDecoder<alloc::sync::Arc<trixdb_sql::frontend_compiler:: |
| 9.7% | trixdb_engine::execution::StatementEnv::dispatch |
| 9.1% | trixdb_sql::query::impl$2::open |
| 9.1% | trixdb_storage::memory_tree::Tree::scan |

## memory-mysql-top_n_sort

9.98 s of CPU time.

**Self time**

| self | function |
|---|---|
| 16.2% | trixdb_storage::key_codec::decode_row_projected_into |
| 14.1% | trixdb_storage::key_codec::decode_v2_column |
| 13.1% | trixdb_executor::operators::sort::compare_rows_for_sort |
| 12.6% | trixdb_executor::operators::filter::impl$4::next_into |
| 7.4% | trixdb_executor::scan::LazyScan::next_row_into |
| 5.5% | trixdb_executor::scan::impl$2::refill_rows::closure$0 |
| 5.4% | trixdb_rowstore::encode::decode_scanned_row_into |
| 4.5% | trixdb_storage::kv::impl$3::visit |
| 2.9% | trixdb_storage::key_codec::PostcardValueCursor::value |
| 2.8% | trixdb_executor::scan::decode_accepted |
| 2.7% | trixdb_storage::key_codec::V2RowView::parse |
| 2.1% | trixdb_storage::key_codec::PostcardValueCursor::varint_u64 |
| 1.8% | trixdb_storage::key_codec::V2RowView::col_slice |
| 1.5% | trixdb_ir::expr::arena::ExprRef::eval_ctx |
| 1.4% | trixdb_storage::memory_tree::impl$4::next |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 99.3% | trixdb_engine::cursor::QueryCursor::next_row |
| 99.3% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::LimitExec> |
| 99.3% | trixdb_executor::operators::filter::impl$4::next_into |
| 99.3% | trixdb_executor::operators::sort::impl$7::next_into |
| 69.1% | trixdb_executor::scan::impl$5::next_into |
| 69.1% | trixdb_executor::scan::LazyScan::next_row_into |
| 61.6% | trixdb_executor::scan::LazyScan::refill_rows |
| 61.3% | trixdb_storage::txn::FrozenReadView::scan_visit |
| 61.3% | trixdb_storage::txn::merged_scan_visit |
| 61.2% | trixdb_storage::kv::impl$3::visit |
| 53.8% | trixdb_executor::scan::impl$2::refill_rows::closure$0 |
| 48.2% | trixdb_executor::scan::decode_accepted |
| 45.5% | trixdb_rowstore::encode::decode_scanned_row_into |
| 40.0% | trixdb_storage::key_codec::decode_row_projected_into |
| 19.1% | trixdb_storage::key_codec::decode_v2_column |
| 14.5% | trixdb_executor::operators::sort::compare_rows_for_sort |
| 5.1% | trixdb_storage::key_codec::PostcardValueCursor::value |
| 2.7% | trixdb_storage::key_codec::V2RowView::parse |
| 2.2% | trixdb_ir::expr::arena::BoundExpr::eval |
| 2.1% | trixdb_storage::key_codec::PostcardValueCursor::varint_u64 |

## memory-mysql-upsert_commit

9.97 s of CPU time.

**Self time**

| self | function |
|---|---|
| 17.3% | ntdll.dll!fun_55ad0 |
| 11.6% | RtlFreeHeap |
| 3.8% | vcruntime140.dll!fun_1e490 |
| 2.3% | trixdb_engine::rights::FunctionOutput::clear_origin |
| 2.0% | RtlAllocateHeap |
| 1.9% | vcruntime140.dll!fun_1c010 |
| 1.7% | ntdll.dll!fun_553e1 |
| 1.7% | trixdb_storage::txn::CoordinatorState::process_batch_with_txns |
| 1.6% | core::hash::BuildHasher::hash_one<std::hash::random::RandomState,ref$<tuple$<u64,alloc::vec::Vec<u8,alloc::alloc::Global> > > > |
| 1.5% | trixdb_storage::memory_tree::insert_recursive |
| 1.5% | RtlQueryPerformanceCounter |
| 1.4% | core::hash::sip::impl$5::write<core::hash::sip::Sip13Rounds> |
| 1.4% | trixdb_engine::session::Session::run_compiled |
| 1.3% | trixdb_storage::memory_tree::Tree::get |
| 1.2% | GetProcessHeap |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 88.9% | trixdb_engine::session::Session::run_admitted |
| 66.3% | trixdb_engine::session::Session::execute_prepared |
| 59.6% | trixdb_engine::session::Session::run_compiled |
| 41.3% | trixdb_engine::execution::StatementEnv::dispatch |
| 35.7% | trixdb_engine::dml::insert_tracked |
| 32.5% | trixdb_engine::session::Session::execute |
| 29.2% | trixdb_engine::session::Session::execute_statement |
| 26.4% | trixdb_engine::session::SessionCore::apply_txn_action |
| 26.0% | trixdb_engine::session::SessionCore::commit_outcome |
| 23.0% | trixdb_storage::txn::Transaction::submit_commit |
| 19.8% | trixdb_engine::upsert::apply |
| 18.9% | trixdb_storage::txn::CoordinatorState::process_batch_with_txns |
| 6.6% | trixdb_engine::dml::TableWriter::update |
| 6.1% | trixdb_storage::txn::LockTable::acquire_impl |
| 5.9% | trixdb_executor::rewrite_visible_payload |
| 5.0% | trixdb_engine::config::LanguageState::capture_runtime_frame |
| 5.0% | trixdb_storage::txn::Transaction::lock_key |
| 4.9% | trixdb_rowstore::mutate::find_conflicting_row |
| 4.1% | trixdb_engine::dml::acquire_dml_row_lock |
| 4.1% | trixdb_storage::kv::impl$4::apply_batch |

## memory-oracle-exists_correlated

9.94 s of CPU time.

**Self time**

| self | function |
|---|---|
| 20.9% | trixdb_storage::memory_tree::Tree::get |
| 19.5% | vcruntime140.dll!fun_1e490 |
| 8.8% | trixdb_sql::frontend_compiler::direct::eval_residual_and_decode |
| 6.6% | trixdb_rowstore::keyutil::index_key_pk_suffix_slice |
| 5.4% | trixdb_storage::key_codec::RawV2Row::decode_into |
| 4.6% | ntdll.dll!fun_55ad0 |
| 4.1% | RtlFreeHeap |
| 2.9% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::index_range::IndexRangeExec<trixdb_sql::frontend_compiler::direct::DirectRowDecoder<alloc |
| 2.3% | trixdb_storage::key_codec::decode_v2_column |
| 2.2% | trixdb_storage::key_codec::V2RowView::col_slice |
| 2.1% | trixdb_storage::txn::FrozenReadView::get_with |
| 2.1% | query_patterns::run_pattern::closure$1 |
| 2.0% | trixdb_executor::index_range::impl$1::refill::closure$0<trixdb_sql::frontend_compiler::direct::DirectRowDecoder<alloc::sync::Arc<trixdb_sql::frontend_compiler:: |
| 1.8% | trixdb_storage::memory_tree::impl$4::next |
| 1.8% | trixdb_storage::kv::impl$3::get_with |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 94.2% | trixdb_engine::cursor::QueryCursor::next_row |
| 93.7% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::index_range::IndexRangeExec<trixdb_sql::frontend_compiler::direct::DirectRowDecoder<alloc |
| 85.9% | trixdb_executor::index_range::impl$2::next_into<trixdb_sql::frontend_compiler::direct::DirectRowDecoder<alloc::sync::Arc<trixdb_sql::frontend_compiler::direct:: |
| 83.2% | trixdb_executor::index_range::IndexWalk::advance |
| 83.2% | trixdb_storage::txn::FrozenReadView::scan_visit |
| 83.2% | trixdb_storage::txn::merged_scan_visit |
| 83.2% | trixdb_storage::kv::impl$3::visit |
| 79.8% | trixdb_executor::index_range::impl$0::advance::closure$0 |
| 71.6% | trixdb_storage::txn::FrozenReadView::get_with |
| 69.4% | trixdb_storage::txn::merged_get_with |
| 69.0% | trixdb_storage::kv::impl$3::get_with |
| 40.1% | trixdb_storage::memory_tree::Tree::get |
| 27.1% | trixdb_executor::index_range::impl$0::advance::closure$0::closure$0::closure$0 |
| 26.7% | trixdb_executor::index_range::impl$1::refill::closure$0<trixdb_sql::frontend_compiler::direct::DirectRowDecoder<alloc::sync::Arc<trixdb_sql::frontend_compiler:: |
| 20.0% | trixdb_sql::frontend_compiler::direct::eval_residual_and_decode |
| 10.3% | trixdb_storage::key_codec::RawV2Row::decode_into |
| 6.7% | trixdb_rowstore::keyutil::index_key_pk_suffix_slice |
| 4.8% | trixdb_executor::volcano::runtime::RowBuf::with_capacity |
| 4.3% | trixdb_sql::frontend_compiler::direct::project_row_vals |
| 2.6% | trixdb_storage::key_codec::decode_v2_column |

## memory-oracle-group_by_status

9.96 s of CPU time.

**Self time**

| self | function |
|---|---|
| 11.7% | ntdll.dll!fun_55ad0 |
| 10.9% | RtlFreeHeap |
| 9.4% | trixdb_storage::key_codec::decode_row_projected_into |
| 7.9% | trixdb_executor::volcano::agg::impl$0::initialize::closure$5<trixdb_ir::expr::arena::BoundExpr> |
| 7.2% | trixdb_executor::volcano::agg::AggState<trixdb_ir::expr::arena::BoundExpr>::update<trixdb_ir::expr::arena::BoundExpr> |
| 7.1% | trixdb_storage::key_codec::decode_v2_column |
| 4.7% | trixdb_rowstore::encode::decode_scanned_row_into |
| 3.1% | trixdb_storage::key_codec::V2RowView::parse |
| 2.8% | core::iter::adapters::map::impl$2::try_fold<enum2$<core::result::Result<enum2$<trixdb_core::types::Value>,enum2$<trixdb_core::error::DbError> > >,core::iter::ad |
| 2.7% | alloc::vec::spec_from_iter::impl$0::from_iter<enum2$<trixdb_core::types::Value>,core::iter::adapters::GenericShunt<core::iter::adapters::map::Map<core::iter::ad |
| 2.5% | trixdb_storage::kv::impl$3::visit |
| 2.1% | core::hash::sip::impl$5::write<core::hash::sip::Sip13Rounds> |
| 2.1% | ntdll.dll!fun_553e1 |
| 2.0% | trixdb_core::numeric::opaque_key_hash |
| 1.7% | trixdb_storage::key_codec::PostcardValueCursor::value |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 99.4% | trixdb_executor::operators::filter::impl$4::next_into |
| 99.4% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExec> |
| 99.4% | trixdb_engine::cursor::QueryCursor::next_row |
| 99.4% | trixdb_executor::operators::sort::impl$7::next_into |
| 99.3% | trixdb_executor::volcano::agg::impl$2::next_into<trixdb_ir::expr::arena::BoundExpr> |
| 99.3% | trixdb_executor::volcano::agg::HashAggregateExec<trixdb_ir::expr::arena::BoundExpr>::initialize<trixdb_ir::expr::arena::BoundExpr> |
| 99.2% | trixdb_executor::scan::impl$5::drain |
| 99.2% | trixdb_executor::operators::filter::impl$11::drain |
| 99.2% | trixdb_executor::scan::LazyScan::scan_each |
| 99.2% | trixdb_storage::txn::FrozenReadView::scan_visit |
| 99.2% | trixdb_storage::txn::merged_scan_visit |
| 99.2% | trixdb_storage::kv::impl$3::visit |
| 52.9% | trixdb_executor::volcano::agg::impl$0::initialize::closure$5<trixdb_ir::expr::arena::BoundExpr> |
| 39.2% | trixdb_executor::scan::decode_accepted |
| 37.7% | trixdb_rowstore::encode::decode_scanned_row_into |
| 33.0% | trixdb_storage::key_codec::decode_row_projected_into |
| 16.1% | trixdb_storage::key_codec::decode_v2_column |
| 9.0% | trixdb_storage::key_codec::PostcardValueCursor::value |
| 8.2% | trixdb_executor::volcano::agg::AggState<trixdb_ir::expr::arena::BoundExpr>::update<trixdb_ir::expr::arena::BoundExpr> |
| 5.1% | trixdb_ir::expr::arena::BoundExpr::eval |

## memory-oracle-in_list_10

9.95 s of CPU time.

**Self time**

| self | function |
|---|---|
| 14.8% | ntdll.dll!fun_55ad0 |
| 9.6% | RtlFreeHeap |
| 8.1% | vcruntime140.dll!fun_1e490 |
| 6.4% | trixdb_storage::memory_tree::Tree::get |
| 6.2% | trixdb_ir::expr::arena::ExprRef::eval_ctx |
| 2.9% | trixdb_ir::expr::arena::ExprRef::node |
| 2.2% | trixdb_storage::key_codec::decode_row_projected_reuse |
| 1.6% | RtlAllocateHeap |
| 1.6% | ntdll.dll!fun_553e1 |
| 1.4% | vcruntime140.dll!fun_1c010 |
| 1.4% | trixdb_ir::expr::arena::ExprRef::try_rebuild<trixdb_dialect_oracle::typing::complete_tree::closure_env$0<trixdb_dialect_oracle::typing::RuntimeHost> > |
| 1.2% | trixdb_core::domain::probe_domain_key |
| 1.2% | GetProcessHeap |
| 1.2% | ntdll.dll!fun_d16a5 |
| 1.1% | trixdb_ir::expr::arena::ExprRef::to_expr |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 63.3% | trixdb_engine::session::Session::execute_prepared |
| 60.6% | trixdb_engine::session::Session::run_admitted |
| 60.4% | trixdb_engine::session::Session::run_compiled |
| 56.3% | trixdb_engine::execution::StatementEnv::dispatch |
| 55.7% | trixdb_sql::query::impl$2::open |
| 55.5% | trixdb_sql::frontend_compiler::program::QueryProgram::open |
| 47.9% | trixdb_sql::frontend_compiler::program::QueryProgram::lower |
| 47.9% | trixdb_sql::frontend_compiler::compiled::open_query |
| 47.8% | trixdb_sql::frontend_compiler::compiled::open_clauses |
| 47.4% | trixdb_sql::frontend_compiler::compiled::open_node |
| 46.3% | trixdb_sql::frontend_compiler::compiled::open_selection |
| 32.0% | trixdb_engine::cursor::QueryCursor::next_row |
| 32.0% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExec> |
| 31.2% | trixdb_executor::operators::filter::impl$4::next_into |
| 31.1% | trixdb_executor::operators::filter::impl$11::next_into |
| 30.2% | trixdb_compiler_port::frame::Frame::expr |
| 29.1% | trixdb_executor::scan::impl$5::next_into |
| 29.0% | trixdb_executor::scan::LazyScan::next_row_into |
| 28.2% | trixdb_executor::scan::LazyScan::begin_partition |
| 27.0% | trixdb_storage::txn::FrozenReadView::get_with |

## memory-oracle-insert_100_commit

2.12 s of CPU time.

**Self time**

| self | function |
|---|---|
| 16.2% | ntdll.dll!fun_55ad0 |
| 9.9% | RtlFreeHeap |
| 8.7% | vcruntime140.dll!fun_1e490 |
| 3.4% | trixdb_storage::memory_tree::insert_recursive |
| 3.1% | core::hash::sip::impl$5::write<core::hash::sip::Sip13Rounds> |
| 2.8% | core::hash::BuildHasher::hash_one<std::hash::random::RandomState,ref$<tuple$<u64,alloc::vec::Vec<u8,alloc::alloc::Global> > > > |
| 1.5% | vcruntime140.dll!fun_1c010 |
| 1.4% | RtlAllocateHeap |
| 1.3% | ntdll.dll!fun_553e1 |
| 1.3% | GetProcessHeap |
| 1.2% | trixdb_storage::memory_tree::Tree::get |
| 1.1% | trixdb_engine::dml::InsertProgram::prepare_row_into |
| 1.1% | alloc::vec::impl$26::drop<tuple$<alloc::sync::Arc<slice2$<u8>,alloc::alloc::Global>,alloc::sync::Arc<slice2$<u8>,alloc::alloc::Global> >,alloc::alloc::Global> |
| 1.0% | trixdb_core::number::Number::try_from_parts<u128> |
| 0.9% | trixdb_engine::session::Session::run_compiled |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 87.2% | trixdb_engine::session::Session::run_admitted |
| 72.5% | trixdb_engine::session::Session::execute_prepared |
| 65.5% | trixdb_engine::session::Session::run_compiled |
| 46.3% | trixdb_engine::execution::StatementEnv::dispatch |
| 45.4% | trixdb_engine::dml::insert_tracked |
| 21.4% | trixdb_engine::session::Session::execute |
| 21.3% | trixdb_engine::session::Session::execute_statement |
| 21.2% | trixdb_engine::session::SessionCore::commit_outcome |
| 21.2% | trixdb_engine::session::SessionCore::apply_txn_action |
| 21.1% | trixdb_storage::txn::Transaction::submit_commit |
| 20.6% | trixdb_storage::txn::CoordinatorState::process_batch_with_txns |
| 20.6% | trixdb_engine::dml::TableWriter::insert |
| 20.6% | trixdb_engine::dml::insert_row_effects_parts |
| 13.2% | trixdb_rowstore::mutate::write_row_and_indexes_visible |
| 13.0% | trixdb_rowstore::mutate::write_row_and_indexes_impl |
| 9.9% | trixdb_storage::kv::impl$4::apply_batch |
| 8.9% | trixdb_storage::txn::Transaction::lock_key |
| 8.7% | trixdb_storage::memory_tree::Tree::insert |
| 8.7% | trixdb_storage::memory_tree::insert_recursive |
| 7.5% | trixdb_storage::txn::LockTable::acquire_impl |

## memory-oracle-insert_commit

9.99 s of CPU time.

**Self time**

| self | function |
|---|---|
| 17.6% | ntdll.dll!fun_55ad0 |
| 10.8% | RtlFreeHeap |
| 5.6% | vcruntime140.dll!fun_1e490 |
| 2.3% | core::hash::sip::impl$5::write<core::hash::sip::Sip13Rounds> |
| 2.2% | core::hash::BuildHasher::hash_one<std::hash::random::RandomState,ref$<tuple$<u64,alloc::vec::Vec<u8,alloc::alloc::Global> > > > |
| 2.0% | trixdb_storage::memory_tree::insert_recursive |
| 1.7% | RtlAllocateHeap |
| 1.5% | ntdll.dll!fun_553e1 |
| 1.5% | vcruntime140.dll!fun_1c010 |
| 1.5% | trixdb_storage::txn::CoordinatorState::process_batch_with_txns |
| 1.4% | trixdb_engine::rights::FunctionOutput::clear_origin |
| 1.3% | trixdb_engine::session::Session::run_compiled |
| 1.2% | GetProcessHeap |
| 1.2% | RtlQueryPerformanceCounter |
| 0.9% | trixdb_storage::memory_tree::Tree::get |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 89.6% | trixdb_engine::session::Session::run_admitted |
| 74.5% | trixdb_engine::session::Session::execute_prepared |
| 66.0% | trixdb_engine::session::Session::run_compiled |
| 48.3% | trixdb_engine::execution::StatementEnv::dispatch |
| 24.7% | trixdb_engine::dml::delete_tracked |
| 24.3% | trixdb_engine::session::Session::execute |
| 23.0% | trixdb_engine::session::Session::execute_statement |
| 22.5% | trixdb_engine::dml::insert_tracked |
| 22.2% | trixdb_engine::session::SessionCore::apply_txn_action |
| 22.1% | trixdb_engine::session::SessionCore::commit_outcome |
| 20.1% | trixdb_storage::txn::Transaction::submit_commit |
| 17.8% | trixdb_storage::txn::CoordinatorState::process_batch_with_txns |
| 7.3% | trixdb_engine::dml::TableWriter::insert |
| 7.3% | trixdb_engine::dml::insert_row_effects_parts |
| 6.9% | trixdb_compiler_port::frame::Frame::expr |
| 6.7% | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > |
| 6.3% | trixdb_engine::dml::TableWriter::delete |
| 6.3% | trixdb_rowstore::mutate::delete_row_and_indexes |
| 6.3% | trixdb_storage::txn::LockTable::acquire_impl |
| 5.9% | trixdb_storage::txn::Transaction::lock_key |

## memory-oracle-join_group_region

10.01 s of CPU time.

**Self time**

| self | function |
|---|---|
| 16.8% | trixdb_storage::memory_tree::Tree::get |
| 15.5% | vcruntime140.dll!fun_1e490 |
| 14.0% | ntdll.dll!fun_55ad0 |
| 6.9% | RtlFreeHeap |
| 3.5% | trixdb_storage::key_codec::decode_row_projected_into |
| 2.5% | core::iter::adapters::cloned::impl$1::fold<core::slice::iter::Iter<enum2$<trixdb_core::types::Value> >,enum2$<trixdb_core::types::Value>,tuple$<>,core::iter::tr |
| 2.1% | trixdb_core::numeric::coerce_numeric |
| 2.0% | ntdll.dll!fun_553e1 |
| 1.8% | core::iter::adapters::map::impl$2::fold<enum2$<trixdb_core::types::Value>,core::slice::iter::Iter<usize>,trixdb_executor::statistics::gather::closure$1::closure |
| 1.5% | trixdb_storage::memory_tree::Tree::scan |
| 1.5% | trixdb_executor::volcano::agg::impl$0::initialize::closure$5<trixdb_ir::expr::arena::BoundExpr> |
| 1.4% | trixdb_storage::key_codec::decode_v2_column |
| 1.4% | RtlAllocateHeap |
| 1.3% | core::iter::adapters::map::impl$2::try_fold<enum2$<core::result::Result<enum2$<trixdb_core::types::Value>,enum2$<trixdb_core::error::DbError> > >,core::iter::ad |
| 1.2% | trixdb_rowstore::encode::decode_scanned_row_into |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 99.5% | trixdb_executor::operators::filter::impl$4::next_into |
| 99.5% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExec> |
| 99.5% | trixdb_engine::cursor::QueryCursor::next_row |
| 99.5% | trixdb_executor::operators::sort::impl$7::next_into |
| 99.5% | trixdb_executor::volcano::agg::impl$2::next_into<trixdb_ir::expr::arena::BoundExpr> |
| 99.5% | trixdb_executor::volcano::agg::HashAggregateExec<trixdb_ir::expr::arena::BoundExpr>::initialize<trixdb_ir::expr::arena::BoundExpr> |
| 99.5% | trixdb_executor::operators::filter::impl$11::drain |
| 99.5% | trixdb_executor::volcano::runtime::Executor::drain<trixdb_executor::volcano::join::IndexedNestedLoopExec<trixdb_ir::expr::arena::BoundExpr> > |
| 90.0% | trixdb_executor::volcano::join::impl$5::next_into<trixdb_ir::expr::arena::BoundExpr> |
| 59.5% | trixdb_executor::inl::impl$0::next_row |
| 58.7% | trixdb_executor::scan::LazyScan::next_row |
| 57.7% | trixdb_executor::scan::LazyScan::refill_index_probe |
| 39.5% | trixdb_storage::txn::FrozenReadView::get_with |
| 39.0% | trixdb_storage::txn::merged_get_with |
| 38.9% | trixdb_storage::kv::impl$3::get_with |
| 29.1% | trixdb_storage::memory_tree::Tree::get |
| 15.2% | trixdb_executor::volcano::join::IndexedNestedLoopExec<trixdb_ir::expr::arena::BoundExpr>::key_matches_in<trixdb_ir::expr::arena::BoundExpr> |
| 10.6% | trixdb_storage::txn::FrozenReadView::scan_visit |
| 10.5% | trixdb_storage::txn::merged_scan_visit |
| 10.5% | trixdb_storage::kv::impl$3::visit |

## memory-oracle-left_join_3

9.97 s of CPU time.

**Self time**

| self | function |
|---|---|
| 17.5% | ntdll.dll!fun_55ad0 |
| 10.0% | RtlFreeHeap |
| 9.7% | trixdb_storage::memory_tree::Tree::scan |
| 9.4% | vcruntime140.dll!fun_1e490 |
| 2.2% | core::iter::adapters::cloned::impl$1::fold<core::slice::iter::Iter<enum2$<trixdb_core::types::Value> >,enum2$<trixdb_core::types::Value>,tuple$<>,core::iter::tr |
| 2.1% | vcruntime140.dll!fun_1c010 |
| 2.0% | RtlAllocateHeap |
| 2.0% | ntdll.dll!fun_553e1 |
| 1.5% | trixdb_core::numeric::coerce_numeric |
| 1.5% | trixdb_storage::key_codec::decode_row_projected_into |
| 1.4% | trixdb_storage::memory_tree::Tree::get |
| 1.2% | GetProcessHeap |
| 1.2% | core::iter::adapters::map::impl$2::fold<enum2$<trixdb_core::types::Value>,core::slice::iter::Iter<usize>,trixdb_executor::statistics::gather::closure$1::closure |
| 1.2% | trixdb_core::number::Number::try_from_parts<u128> |
| 1.0% | trixdb_storage::memory_tree::impl$4::next |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 72.0% | trixdb_engine::cursor::QueryCursor::next_row |
| 71.9% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExec> |
| 71.4% | trixdb_executor::operators::filter::impl$4::next_into |
| 71.3% | trixdb_executor::operators::filter::impl$11::next_into |
| 71.1% | trixdb_executor::volcano::join::impl$5::next_into<trixdb_ir::expr::arena::BoundExpr> |
| 36.0% | trixdb_executor::inl::impl$0::next_row |
| 35.3% | trixdb_executor::scan::LazyScan::next_row |
| 27.5% | trixdb_executor::volcano::join::IndexedNestedLoopExec<trixdb_ir::expr::arena::BoundExpr>::refill_chunk<trixdb_ir::expr::arena::BoundExpr> |
| 27.2% | trixdb_storage::txn::FrozenReadView::scan_visit |
| 27.0% | trixdb_storage::txn::merged_scan_visit |
| 27.0% | trixdb_storage::kv::impl$3::visit |
| 23.2% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::volcano::join::IndexedNestedLoopExec<trixdb_ir::expr::arena::BoundExpr> > |
| 22.8% | trixdb_engine::session::Session::execute_prepared |
| 22.5% | trixdb_executor::scan::LazyScan::refill_rows |
| 20.6% | trixdb_engine::session::Session::run_admitted |
| 20.5% | trixdb_engine::session::Session::run_compiled |
| 17.4% | trixdb_storage::memory_tree::Tree::scan |
| 17.1% | trixdb_engine::execution::StatementEnv::dispatch |
| 16.5% | trixdb_sql::query::impl$2::open |
| 16.3% | trixdb_sql::frontend_compiler::program::QueryProgram::open |

## memory-oracle-lob_read_100k

9.96 s of CPU time.

**Self time**

| self | function |
|---|---|
| 65.1% | query_patterns::run_pattern::closure$1 |
| 7.9% | core::str::converts::from_utf8 |
| 4.2% | vcruntime140.dll!fun_1bc50 |
| 2.9% | ntdll.dll!fun_55ad0 |
| 2.3% | ntdll.dll!fun_a7ac |
| 1.8% | RtlFreeHeap |
| 1.2% | trixdb_engine::rights::FunctionOutput::clear_origin |
| 1.1% | vcruntime140.dll!fun_1e490 |
| 0.7% | ntdll.dll!fun_7210 |
| 0.6% | trixdb_storage::memory_tree::Tree::get |
| 0.5% | trixdb_engine::session::Session::run_compiled |
| 0.5% | ntdll.dll!fun_8640 |
| 0.4% | vcruntime140.dll!fun_1c010 |
| 0.4% | GetProcessHeap |
| 0.4% | RtlAllocateHeap |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 30.4% | trixdb_engine::session::Session::execute_prepared |
| 25.2% | trixdb_engine::session::Session::run_admitted |
| 24.5% | trixdb_engine::session::Session::run_compiled |
| 18.1% | trixdb_engine::execution::StatementEnv::dispatch |
| 17.6% | trixdb_sql::query::impl$2::open |
| 17.3% | trixdb_sql::frontend_compiler::direct::execute_txn |
| 17.3% | trixdb_sql::frontend_compiler::direct::try_execute_direct_point |
| 15.0% | trixdb_executor::read_row_bytes_with |
| 15.0% | trixdb_storage::txn::Transaction::get_with |
| 14.9% | trixdb_storage::txn::merged_get_with |
| 14.9% | trixdb_storage::kv::impl$3::get_with |
| 13.8% | trixdb_sql::frontend_compiler::direct::eval_residual_and_decode |
| 13.7% | trixdb_storage::key_codec::RawV2Row::decode_into |
| 13.6% | trixdb_storage::key_codec::decode_v2_column |
| 13.5% | trixdb_storage::key_codec::PostcardValueCursor::value |
| 2.2% | trixdb_engine::session::Session::validate_handle_generation |
| 1.9% | trixdb_engine::session::Session::authorize |
| 1.7% | trixdb_engine::session::Session::validate_handle_identity |
| 1.6% | trixdb_engine::result::ContextFingerprint::to_bind_key |
| 1.4% | trixdb_engine::prepared::object_version_matches |

## memory-oracle-lob_write_100k

9.98 s of CPU time.

**Self time**

| self | function |
|---|---|
| 40.9% | vcruntime140.dll!fun_1bc50 |
| 12.4% | core::str::count::do_count_chars |
| 6.6% | core::str::converts::from_utf8 |
| 5.5% | ntdll.dll!fun_55ad0 |
| 4.9% | ntdll.dll!fun_7210 |
| 3.1% | RtlFreeHeap |
| 2.4% | ntdll.dll!fun_a7ac |
| 1.2% | vcruntime140.dll!fun_1e490 |
| 0.8% | ntdll.dll!fun_8640 |
| 0.6% | RtlAllocateHeap |
| 0.5% | ntdll.dll!fun_553e1 |
| 0.5% | ntdll.dll!fun_9609c |
| 0.5% | trixdb_storage::memory_tree::insert_recursive |
| 0.5% | trixdb_storage::txn::CoordinatorState::process_batch_with_txns |
| 0.4% | trixdb_engine::dml::update_tracked |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 95.7% | trixdb_engine::session::Session::run_admitted |
| 84.6% | trixdb_engine::session::Session::execute_prepared |
| 82.4% | trixdb_engine::session::Session::run_compiled |
| 78.3% | trixdb_engine::execution::StatementEnv::dispatch |
| 78.0% | trixdb_engine::dml::update_tracked |
| 20.7% | trixdb_core::types::impl$37::clone |
| 14.6% | trixdb_executor::scan::scan_table_rows |
| 14.4% | trixdb_executor::scan::point_row |
| 14.2% | trixdb_storage::txn::FrozenReadView::get_with |
| 14.1% | trixdb_storage::txn::merged_get_with |
| 14.1% | trixdb_storage::kv::impl$3::get_with |
| 14.0% | trixdb_engine::session::Session::execute |
| 13.4% | trixdb_executor::scan::scan_index_range::closure$0::closure$0::closure$0 |
| 13.4% | trixdb_rowstore::encode::decode_scanned_row |
| 13.4% | trixdb_storage::key_codec::decode_row |
| 13.4% | trixdb_storage::key_codec::decode_row_into |
| 13.2% | trixdb_engine::session::Session::execute_statement |
| 13.2% | trixdb_storage::key_codec::decode_v2_column |
| 13.1% | trixdb_storage::key_codec::PostcardValueCursor::value |
| 12.8% | trixdb_engine::session::SessionCore::apply_txn_action |

## memory-oracle-pk_point

9.94 s of CPU time.

**Self time**

| self | function |
|---|---|
| 13.5% | ntdll.dll!fun_55ad0 |
| 10.0% | RtlFreeHeap |
| 8.0% | vcruntime140.dll!fun_1e490 |
| 5.5% | trixdb_storage::memory_tree::Tree::get |
| 3.3% | trixdb_engine::session::Session::run_compiled |
| 2.4% | trixdb_engine::rights::FunctionOutput::clear_origin |
| 2.3% | vcruntime140.dll!fun_1c010 |
| 1.8% | RtlAllocateHeap |
| 1.6% | trixdb_catalog::catalog::Catalog::pin |
| 1.6% | trixdb_sql::frontend_compiler::direct::eval_residual_and_decode |
| 1.6% | ntdll.dll!fun_553e1 |
| 1.6% | trixdb_storage::key_codec::decode_v2_column |
| 1.3% | trixdb_sql::frontend_compiler::direct::try_execute_direct_point |
| 1.3% | GetProcessHeap |
| 1.1% | trixdb_sql::frontend_compiler::ReadContext::of_query |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 93.4% | trixdb_engine::session::Session::execute_prepared |
| 75.6% | trixdb_engine::session::Session::run_admitted |
| 73.4% | trixdb_engine::session::Session::run_compiled |
| 40.3% | trixdb_engine::execution::StatementEnv::dispatch |
| 38.1% | trixdb_sql::query::impl$2::open |
| 36.3% | trixdb_sql::frontend_compiler::direct::execute_txn |
| 36.1% | trixdb_sql::frontend_compiler::direct::try_execute_direct_point |
| 19.0% | trixdb_executor::read_row_bytes_with |
| 19.0% | trixdb_storage::txn::Transaction::get_with |
| 18.6% | trixdb_storage::txn::merged_get_with |
| 18.5% | trixdb_storage::kv::impl$3::get_with |
| 10.7% | trixdb_storage::memory_tree::Tree::get |
| 8.5% | trixdb_engine::session::Session::authorize |
| 8.1% | trixdb_engine::session::Session::validate_handle_generation |
| 7.4% | trixdb_sql::frontend_compiler::direct::eval_residual_and_decode |
| 6.0% | trixdb_engine::result::ContextFingerprint::to_bind_key |
| 5.9% | trixdb_engine::config::LanguageState::capture_runtime_frame |
| 5.9% | trixdb_engine::session::Session::validate_handle_identity |
| 5.7% | trixdb_engine::prepared::object_version_matches |
| 5.5% | trixdb_storage::key_codec::RawV2Row::decode_into |

## memory-oracle-pk_range_100

9.96 s of CPU time.

**Self time**

| self | function |
|---|---|
| 12.0% | ntdll.dll!fun_55ad0 |
| 9.3% | trixdb_storage::key_codec::decode_v2_column |
| 8.7% | trixdb_executor::operators::filter::impl$4::next_into |
| 8.4% | RtlFreeHeap |
| 6.2% | trixdb_storage::key_codec::decode_row_projected_into |
| 3.1% | query_patterns::run_pattern::closure$1 |
| 2.8% | trixdb_executor::scan::impl$2::refill_rows::closure$0 |
| 2.7% | trixdb_storage::key_codec::V2RowView::parse |
| 2.6% | vcruntime140.dll!fun_1e490 |
| 2.4% | trixdb_storage::kv::impl$3::visit |
| 2.2% | trixdb_storage::memory_tree::Tree::scan |
| 2.1% | trixdb_executor::scan::decode_accepted |
| 2.1% | trixdb_storage::key_codec::V2RowView::col_slice |
| 2.0% | trixdb_rowstore::encode::decode_scanned_row_into |
| 2.0% | trixdb_executor::scan::LazyScan::next_row_into |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 71.5% | trixdb_engine::cursor::QueryCursor::next_row |
| 70.6% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExec> |
| 66.1% | trixdb_executor::operators::filter::impl$4::next_into |
| 55.3% | trixdb_executor::operators::filter::impl$11::next_into |
| 48.1% | trixdb_executor::scan::impl$5::next_into |
| 48.0% | trixdb_executor::scan::LazyScan::next_row_into |
| 45.0% | trixdb_executor::scan::LazyScan::refill_rows |
| 44.1% | trixdb_storage::txn::FrozenReadView::scan_visit |
| 44.0% | trixdb_storage::txn::merged_scan_visit |
| 44.0% | trixdb_storage::kv::impl$3::visit |
| 35.2% | trixdb_executor::scan::impl$2::refill_rows::closure$0 |
| 31.7% | trixdb_executor::scan::decode_accepted |
| 29.6% | trixdb_rowstore::encode::decode_scanned_row_into |
| 27.6% | trixdb_storage::key_codec::decode_row_projected_into |
| 18.1% | trixdb_engine::session::Session::execute_prepared |
| 16.3% | trixdb_engine::session::Session::run_admitted |
| 16.1% | trixdb_engine::session::Session::run_compiled |
| 13.4% | trixdb_engine::execution::StatementEnv::dispatch |
| 13.0% | trixdb_sql::query::impl$2::open |
| 12.8% | trixdb_sql::frontend_compiler::program::QueryProgram::open |

## memory-oracle-scalar_subquery

9.97 s of CPU time.

**Self time**

| self | function |
|---|---|
| 14.9% | trixdb_storage::memory_tree::Tree::get |
| 14.1% | ntdll.dll!fun_55ad0 |
| 12.9% | vcruntime140.dll!fun_1e490 |
| 9.5% | RtlFreeHeap |
| 3.2% | trixdb_storage::key_codec::decode_row_projected_into |
| 2.6% | trixdb_rowstore::keyutil::index_key_pk_suffix_slice |
| 2.3% | vcruntime140.dll!fun_1c010 |
| 2.0% | trixdb_storage::memory_tree::Tree::scan |
| 1.6% | RtlAllocateHeap |
| 1.5% | ntdll.dll!fun_553e1 |
| 1.3% | trixdb_rowstore::encode::decode_scanned_row_into |
| 1.1% | GetProcessHeap |
| 1.0% | trixdb_storage::key_codec::decode_v2_column |
| 0.8% | trixdb_storage::memory_tree::impl$4::next |
| 0.8% | std::sys::alloc::windows::process_heap_alloc |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 95.0% | trixdb_engine::cursor::QueryCursor::next_row |
| 94.8% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExec> |
| 94.5% | trixdb_executor::operators::filter::impl$4::next_into |
| 91.1% | trixdb_ir::expr::arena::BoundExpr::eval |
| 91.1% | trixdb_ir::expr::arena::ExprRef::eval_ctx |
| 91.0% | trixdb_executor::operators::filter::impl$6::eval_slot |
| 90.9% | trixdb_sql::subquery_runner::impl$2::scalar |
| 54.8% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::volcano::agg::HashAggregateExec<trixdb_ir::expr::arena::BoundExpr> > |
| 54.3% | trixdb_executor::volcano::agg::impl$2::next_into<trixdb_ir::expr::arena::BoundExpr> |
| 54.1% | trixdb_executor::volcano::agg::HashAggregateExec<trixdb_ir::expr::arena::BoundExpr>::initialize<trixdb_ir::expr::arena::BoundExpr> |
| 49.0% | trixdb_storage::txn::FrozenReadView::scan_visit |
| 49.0% | trixdb_storage::txn::merged_scan_visit |
| 49.0% | trixdb_storage::kv::impl$3::visit |
| 48.3% | trixdb_executor::operators::filter::impl$11::drain |
| 48.3% | trixdb_executor::scan::impl$5::drain |
| 48.2% | trixdb_executor::scan::LazyScan::scan_each |
| 41.4% | trixdb_executor::scan::impl$2::scan_each_inner::closure$2 |
| 32.4% | trixdb_storage::txn::FrozenReadView::get_with |
| 32.3% | trixdb_storage::txn::merged_get_with |
| 32.2% | trixdb_storage::kv::impl$3::get_with |

## memory-oracle-scan_filter

9.96 s of CPU time.

**Self time**

| self | function |
|---|---|
| 26.0% | trixdb_ir::expr::arena::ExprRef::eval_ctx |
| 14.0% | trixdb_storage::key_codec::decode_row_projected_reuse |
| 11.9% | trixdb_storage::key_codec::decode_v2_column |
| 8.1% | trixdb_storage::key_codec::V2RowView::parse |
| 6.4% | trixdb_storage::kv::impl$3::visit |
| 4.8% | trixdb_executor::scan::decode_accepted |
| 3.7% | trixdb_storage::memory_tree::impl$4::next |
| 3.7% | trixdb_storage::key_codec::PostcardValueCursor::value |
| 3.5% | trixdb_ir::expr::coerce::Comparer::between |
| 3.4% | trixdb_ir::expr::coerce::column_domain |
| 2.9% | trixdb_ir::expr::arena::ExprRef::node |
| 1.7% | core::ops::function::FnOnce::call_once<trixdb_executor::scan::impl$2::scan_each_inner::closure_env$1,tuple$<ref$<slice2$<u8> >,ref$<slice2$<u8> > > > |
| 1.7% | trixdb_storage::key_codec::PostcardValueCursor::varint_u64 |
| 1.4% | trixdb_executor::scan::ScanFilter::accepts_row |
| 0.9% | alloc::slice::impl$7::clone_into<enum2$<trixdb_core::types::Value>,alloc::alloc::Global> |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 98.9% | trixdb_engine::cursor::QueryCursor::next_row |
| 98.9% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::volcano::agg::HashAggregateExec<trixdb_ir::expr::arena::BoundExpr> > |
| 98.9% | trixdb_executor::volcano::agg::HashAggregateExec<trixdb_ir::expr::arena::BoundExpr>::initialize<trixdb_ir::expr::arena::BoundExpr> |
| 98.9% | trixdb_executor::volcano::agg::impl$2::next_into<trixdb_ir::expr::arena::BoundExpr> |
| 98.8% | trixdb_executor::scan::impl$5::drain |
| 98.8% | trixdb_executor::operators::filter::impl$11::drain |
| 98.8% | trixdb_executor::scan::LazyScan::scan_each |
| 98.8% | trixdb_storage::txn::FrozenReadView::scan_visit |
| 98.8% | trixdb_storage::txn::merged_scan_visit |
| 98.8% | trixdb_storage::kv::impl$3::visit |
| 85.1% | trixdb_executor::scan::decode_accepted |
| 40.3% | trixdb_storage::key_codec::decode_row_projected_reuse |
| 39.0% | trixdb_executor::scan::ScanFilter::accepts_row |
| 37.6% | trixdb_ir::expr::arena::BoundExpr::eval |
| 37.3% | trixdb_ir::expr::arena::ExprRef::eval_ctx |
| 17.2% | trixdb_storage::key_codec::decode_v2_column |
| 8.1% | trixdb_storage::key_codec::V2RowView::parse |
| 7.4% | trixdb_ir::expr::coerce::Comparer::between |
| 5.3% | trixdb_storage::key_codec::PostcardValueCursor::value |
| 4.3% | trixdb_storage::memory_tree::impl$4::next |

## memory-oracle-secondary_eq

9.97 s of CPU time.

**Self time**

| self | function |
|---|---|
| 18.4% | vcruntime140.dll!fun_1e490 |
| 17.0% | trixdb_storage::memory_tree::Tree::get |
| 9.0% | ntdll.dll!fun_55ad0 |
| 6.1% | RtlFreeHeap |
| 5.0% | trixdb_storage::memory_tree::Tree::scan |
| 4.6% | trixdb_sql::frontend_compiler::direct::eval_residual_and_decode |
| 4.3% | trixdb_rowstore::keyutil::index_key_pk_suffix_slice |
| 2.2% | trixdb_storage::key_codec::decode_v2_column |
| 1.3% | trixdb_engine::rights::FunctionOutput::clear_origin |
| 1.2% | trixdb_storage::memory_tree::impl$4::next |
| 1.1% | vcruntime140.dll!fun_1c010 |
| 1.0% | RtlAllocateHeap |
| 1.0% | trixdb_engine::session::Session::run_compiled |
| 0.9% | trixdb_executor::index_range::impl$1::refill::closure$0<trixdb_sql::frontend_compiler::direct::DirectRowDecoder<alloc::sync::Arc<trixdb_sql::frontend_compiler:: |
| 0.8% | ntdll.dll!fun_553e1 |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 64.8% | trixdb_engine::cursor::QueryCursor::next_row |
| 64.8% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::index_range::IndexRangeExec<trixdb_sql::frontend_compiler::direct::DirectRowDecoder<alloc |
| 62.9% | trixdb_executor::index_range::impl$2::next_into<trixdb_sql::frontend_compiler::direct::DirectRowDecoder<alloc::sync::Arc<trixdb_sql::frontend_compiler::direct:: |
| 61.9% | trixdb_executor::index_range::IndexWalk::advance |
| 61.9% | trixdb_storage::txn::FrozenReadView::scan_visit |
| 61.8% | trixdb_storage::txn::merged_scan_visit |
| 61.8% | trixdb_storage::kv::impl$3::visit |
| 49.6% | trixdb_executor::index_range::impl$0::advance::closure$0 |
| 45.0% | trixdb_storage::txn::FrozenReadView::get_with |
| 44.4% | trixdb_storage::txn::merged_get_with |
| 44.3% | trixdb_storage::kv::impl$3::get_with |
| 30.5% | trixdb_storage::memory_tree::Tree::get |
| 28.7% | trixdb_engine::session::Session::execute_prepared |
| 22.0% | trixdb_engine::session::Session::run_admitted |
| 21.1% | trixdb_engine::session::Session::run_compiled |
| 13.7% | trixdb_executor::index_range::impl$0::advance::closure$0::closure$0::closure$0 |
| 13.6% | trixdb_executor::index_range::impl$1::refill::closure$0<trixdb_sql::frontend_compiler::direct::DirectRowDecoder<alloc::sync::Arc<trixdb_sql::frontend_compiler:: |
| 10.5% | trixdb_engine::execution::StatementEnv::dispatch |
| 10.4% | trixdb_sql::frontend_compiler::direct::eval_residual_and_decode |
| 9.8% | trixdb_storage::memory_tree::Tree::scan |

## memory-oracle-top_n_sort

9.98 s of CPU time.

**Self time**

| self | function |
|---|---|
| 16.8% | trixdb_storage::key_codec::decode_row_projected_into |
| 13.6% | trixdb_executor::operators::filter::impl$4::next_into |
| 12.8% | trixdb_storage::key_codec::decode_v2_column |
| 11.8% | trixdb_executor::operators::sort::compare_rows_for_sort |
| 7.0% | trixdb_executor::scan::LazyScan::next_row_into |
| 5.0% | trixdb_rowstore::encode::decode_scanned_row_into |
| 4.4% | trixdb_storage::kv::impl$3::visit |
| 4.3% | trixdb_executor::scan::impl$2::refill_rows::closure$0 |
| 3.7% | trixdb_storage::key_codec::V2RowView::parse |
| 3.1% | trixdb_storage::key_codec::PostcardValueCursor::value |
| 3.0% | trixdb_executor::scan::decode_accepted |
| 2.6% | trixdb_ir::expr::arena::ExprRef::eval_ctx |
| 1.7% | trixdb_storage::key_codec::V2RowView::col_slice |
| 1.7% | trixdb_storage::key_codec::PostcardValueCursor::varint_u64 |
| 1.6% | trixdb_storage::memory_tree::impl$4::next |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 99.2% | trixdb_executor::operators::filter::impl$4::next_into |
| 99.2% | trixdb_engine::cursor::QueryCursor::next_row |
| 99.2% | trixdb_executor::operators::sort::impl$7::next_into |
| 99.2% | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::LimitExec> |
| 68.1% | trixdb_executor::operators::filter::impl$11::next_into |
| 67.0% | trixdb_executor::scan::impl$5::next_into |
| 67.0% | trixdb_executor::scan::LazyScan::next_row_into |
| 59.9% | trixdb_executor::scan::LazyScan::refill_rows |
| 59.6% | trixdb_storage::txn::FrozenReadView::scan_visit |
| 59.6% | trixdb_storage::txn::merged_scan_visit |
| 59.6% | trixdb_storage::kv::impl$3::visit |
| 52.1% | trixdb_executor::scan::impl$2::refill_rows::closure$0 |
| 47.8% | trixdb_executor::scan::decode_accepted |
| 44.8% | trixdb_rowstore::encode::decode_scanned_row_into |
| 39.9% | trixdb_storage::key_codec::decode_row_projected_into |
| 17.5% | trixdb_storage::key_codec::decode_v2_column |
| 12.9% | trixdb_executor::operators::sort::compare_rows_for_sort |
| 4.7% | trixdb_storage::key_codec::PostcardValueCursor::value |
| 3.7% | trixdb_ir::expr::arena::BoundExpr::eval |
| 3.7% | trixdb_storage::key_codec::V2RowView::parse |

## memory-oracle-upsert_commit

9.97 s of CPU time.

**Self time**

| self | function |
|---|---|
| 21.0% | ntdll.dll!fun_55ad0 |
| 13.9% | RtlFreeHeap |
| 3.0% | vcruntime140.dll!fun_1e490 |
| 2.7% | vcruntime140.dll!fun_1c010 |
| 2.3% | RtlAllocateHeap |
| 1.9% | ntdll.dll!fun_553e1 |
| 1.6% | trixdb_ir::expr::arena::ExprRef::node |
| 1.6% | GetProcessHeap |
| 1.0% | trixdb_storage::txn::CoordinatorState::process_batch_with_txns |
| 1.0% | core::hash::BuildHasher::hash_one<std::hash::random::RandomState,ref$<tuple$<u64,alloc::vec::Vec<u8,alloc::alloc::Global> > > > |
| 1.0% | std::sys::alloc::windows::process_heap_alloc |
| 0.9% | core::hash::sip::impl$5::write<core::hash::sip::Sip13Rounds> |
| 0.9% | trixdb_engine::dml::merge_tracked |
| 0.9% | trixdb_storage::memory_tree::insert_recursive |
| 0.9% | alloc::raw_vec::RawVecInner<alloc::alloc::Global>::finish_grow<alloc::alloc::Global> |

**Inclusive time, engine functions**

| total | function |
|---|---|
| 91.9% | trixdb_engine::session::Session::run_admitted |
| 79.9% | trixdb_engine::session::Session::execute_prepared |
| 74.1% | trixdb_engine::session::Session::run_compiled |
| 64.3% | trixdb_engine::execution::StatementEnv::dispatch |
| 63.8% | trixdb_engine::dml::merge_tracked |
| 20.1% | trixdb_engine::dml::merge_target_keys |
| 19.2% | trixdb_engine::dml::WriteEnv::source_rows |
| 19.0% | trixdb_engine::session::Session::execute |
| 19.0% | trixdb_sql::subquery_runner::impl$10::plan |
| 18.7% | trixdb_sql::subquery_runner::SqlSourceQuery::collect |
| 17.5% | trixdb_engine::session::Session::execute_statement |
| 16.7% | trixdb_engine::session::SessionCore::apply_txn_action |
| 16.7% | trixdb_engine::session::SessionCore::commit_outcome |
| 15.0% | trixdb_sql::frontend_compiler::program::QueryProgram::open |
| 14.4% | trixdb_storage::txn::Transaction::submit_commit |
| 11.7% | trixdb_storage::txn::CoordinatorState::process_batch_with_txns |
| 11.4% | trixdb_sql::frontend_compiler::program::QueryProgram::lower |
| 11.3% | trixdb_sql::frontend_compiler::compiled::open_query |
| 11.2% | trixdb_sql::frontend_compiler::compiled::open_clauses |
| 10.8% | trixdb_sql::frontend_compiler::compiled::open_node |
