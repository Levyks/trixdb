# Allocation sites (dhat)
Memory backend, prepared statements, 20 warmup + 200 timed executions, heap profiled after the dataset load. Each table lists the call sites with the most allocations; `site` is the first frame outside the allocator and standard library, `via` the next distinct engine frame. Counts cover all 220 executions.

## mysql-group_by_status

Total 23,428,379 allocations, 869,748 KiB (106,493 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 5,850,000 | 25.0% | 29,674 | trixdb_storage::key_codec::PostcardValueCursor::value (trixdb-storage\src\key_codec.rs:1328:0) | trixdb_storage::key_codec::decode_v2_column (trixdb-storage\src\key_codec.rs:812:0) |
| 5,850,000 | 25.0% | 29,674 | trixdb_ir::expr::arena::ExprRef::eval_ctx (src\expr\eval.rs:74:0) | trixdb_ir::expr::arena::ExprRef::eval (src\expr\eval.rs:55:0) |
| 5,850,000 | 25.0% | 731,250 | trixdb_executor::volcano::agg::impl$0::initialize::closure$5<trixdb_ir::expr::arena::BoundExpr> (src\volcano\agg.rs:446: | trixdb_executor::scan::impl$5::drain::closure$0 (trixdb-executor\src\scan.rs:2129:0) |
| 5,850,000 | 25.0% | 76,487 | trixdb_core::collation::Collation::ascii_key (src\collation\mod.rs:723:0) | trixdb_core::collation::Collation::key (src\collation\mod.rs:706:0) |
| 1,755 | 0.0% | 32 | trixdb_core::types::impl$36::fmt (trixdb-core\src\types.rs:320:0) | query_patterns::run_pattern::closure$1 (src\bin\query_patterns.rs:867:0) |
| 1,180 | 0.0% | 83 | trixdb_sql::frontend_compiler::compiled::open_node::closure$9 (src\frontend_compiler\compiled.rs:575:0) | trixdb_sql::frontend_compiler::compiled::Opened::wrap<trixdb_sql::frontend_compiler::compiled::open_ |
| 1,170 | 0.0% | 238 | trixdb_executor::volcano::agg::HashAggregateExec<trixdb_ir::expr::arena::BoundExpr>::initialize<trixdb_ir::expr::arena:: | trixdb_executor::volcano::agg::impl$2::next_into<trixdb_ir::expr::arena::BoundExpr> (src\volcano\agg |
| 1,053 | 0.0% | 17 | trixdb_core::types::impl$41::clone (trixdb-core\src\types.rs:452:0) | trixdb_executor::operators::sort::SortExec::new (src\operators\sort.rs:515:0) |
| 954 | 0.0% | 56 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:871:0) | trixdb_ir::expr::arena::BoundExpr::column (src\expr\arena.rs:1033:0) |
| 819 | 0.0% | 67 | trixdb_executor::volcano::agg::impl$0::initialize::closure$5<trixdb_ir::expr::arena::BoundExpr> (src\volcano\agg.rs:466: | trixdb_executor::scan::impl$5::drain::closure$0 (trixdb-executor\src\scan.rs:2129:0) |
| 708 | 0.0% | 41 | trixdb_sql::frontend_compiler::compiled::open_scan (src\frontend_compiler\compiled.rs:1047:0) | trixdb_sql::frontend_compiler::compiled::open_node (src\frontend_compiler\compiled.rs:433:0) |
| 702 | 0.0% | 4 | trixdb_catalog::catalog::CatalogState::table (trixdb-catalog\src\catalog.rs:1520:0) | trixdb_engine::prepared::object_version_matches (trixdb-engine\src\prepared.rs:233:0) |
| 702 | 0.0% | 88 | trixdb_executor::volcano::runtime::RowBuf::with_capacity (src\volcano\runtime.rs:110:0) | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExe |
| 590 | 0.0% | 34 | trixdb_sql::frontend_compiler::compiled::open_clauses (src\frontend_compiler\compiled.rs:384:0) | trixdb_sql::frontend_compiler::compiled::open_query (src\frontend_compiler\compiled.rs:281:0) |
| 590 | 0.0% | 34 | trixdb_sql::frontend_compiler::compiled::open_clauses (src\frontend_compiler\compiled.rs:341:0) | trixdb_sql::frontend_compiler::compiled::open_query (src\frontend_compiler\compiled.rs:281:0) |

## mysql-in_list_10

Total 110,762 allocations, 9,811 KiB (503 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 12,863 | 11.6% | 759 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:871:0) | trixdb_ir::expr::arena::BoundExpr::literal (src\expr\arena.rs:999:0) |
| 6,040 | 5.5% | 862 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:871:0) | trixdb_ir::expr::arena::BoundExpr::bind_slot (src\expr\arena.rs:1003:0) |
| 5,050 | 4.6% | 702 | trixdb_ir::expr::arena::ExprRef::to_expr (src\expr\arena.rs:605:0) | trixdb_ir::expr::fold::fold_constants::closure$0 (src\expr\fold.rs:31:0) |
| 4,000 | 3.6% | 234 | trixdb_ir::expr::arena::ExprRef::to_expr (src\expr\arena.rs:605:0) | trixdb_dialect_mysql::expression::Binder<dyn$<trixdb_frontend_support::lower::LowerHost> >::align_ty |
| 2,425 | 2.2% | 1,142 | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > (src\expr\arena.rs:920:0) | trixdb_compiler_port::frame::Frame::expr (trixdb-compiler-port\src\frame.rs:97:0) |
| 2,423 | 2.2% | 95 | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > (src\expr\arena.rs:962:0) | trixdb_compiler_port::frame::Frame::expr (trixdb-compiler-port\src\frame.rs:97:0) |
| 2,423 | 2.2% | 57 | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > (src\expr\arena.rs:923:0) | trixdb_compiler_port::frame::Frame::expr (trixdb-compiler-port\src\frame.rs:97:0) |
| 2,420 | 2.2% | 151 | trixdb_executor::volcano::runtime::RowBuf::with_capacity (src\volcano\runtime.rs:110:0) | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExe |
| 2,420 | 2.2% | 82 | trixdb_executor::scan::LazyScan::begin_partition (trixdb-executor\src\scan.rs:1390:0) | trixdb_executor::scan::LazyScan::next_row_into (trixdb-executor\src\scan.rs:1352:0) |
| 2,200 | 2.0% | 275 | trixdb_storage::key_codec::decode_row_v2_complement_into (trixdb-storage\src\key_codec.rs:891:0) | trixdb_executor::scan::decode_accepted (trixdb-executor\src\scan.rs:998:0) |
| 2,200 | 2.0% | 34 | trixdb_storage::key_codec::row_key (trixdb-storage\src\key_codec.rs:151:0) | trixdb_executor::scan::encode_access::closure$0 (trixdb-executor\src\scan.rs:153:0) |
| 2,020 | 1.8% | 118 | trixdb_ir::expr::arena::ExprRef::to_expr (src\expr\arena.rs:605:0) | trixdb_planner::access::impl$3::compile::closure$1 (trixdb-planner\src\access.rs:319:0) |
| 2,020 | 1.8% | 118 | trixdb_ir::expr::arena::ExprRef::to_expr (src\expr\arena.rs:605:0) | trixdb_planner::access::impl$3::compile::closure$1 (trixdb-planner\src\access.rs:318:0) |
| 2,000 | 1.8% | 8 | trixdb_ir::expr::arena::BoundExpr::scalar (src\expr\arena.rs:1141:0) | trixdb_frontend_support::expr_bind::Binder::bind_placeholder_slot (trixdb-frontend-support\src\expr_ |
| 2,000 | 1.8% | 16 | trixdb_ir::expr::arena::BoundExpr::assemble<alloc::vec::Vec<trixdb_ir::expr::arena::BoundExpr,alloc::alloc::Global> > (s | trixdb_ir::expr::arena::BoundExpr::scalar (src\expr\arena.rs:1143:0) |

## mysql-insert_100_commit

Total 6,432,668 allocations, 481,420 KiB (29,239 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 2,573,120 | 40.0% | 243,497 | trixdb_storage::txn::Transaction::put (trixdb-storage\src\txn.rs:2496:0) | trixdb_rowstore::mutate::write_row_and_indexes_impl (trixdb-rowstore\src\mutate.rs:387:0) |
| 1,089,000 | 16.9% | 43,696 | trixdb_storage::kv::impl$8::clone (trixdb-storage\src\kv.rs:35:0) | trixdb_storage::txn::Transaction::put (trixdb-storage\src\txn.rs:2496:0) |
| 176,000 | 2.7% | 10,312 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:871:0) | trixdb_ir::expr::arena::BoundExpr::literal (src\expr\arena.rs:999:0) |
| 88,000 | 1.4% | 3,427 | trixdb_storage::kv::impl$4::apply_batch (trixdb-storage\src\kv.rs:402:0) | trixdb_storage::txn::CoordinatorState::process_batch_with_txns (trixdb-storage\src\txn.rs:1113:0) |
| 88,000 | 1.4% | 34,375 | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > (src\expr\arena.rs:920:0) | trixdb_compiler_port::frame::Frame::expr (trixdb-compiler-port\src\frame.rs:97:0) |
| 88,000 | 1.4% | 3,438 | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > (src\expr\arena.rs:962:0) | trixdb_compiler_port::frame::Frame::expr (trixdb-compiler-port\src\frame.rs:97:0) |
| 88,000 | 1.4% | 1,762 | trixdb_storage::txn::CoordinatorState::process_batch_with_txns (trixdb-storage\src\txn.rs:1055:0) | trixdb_storage::txn::Transaction::submit_commit (trixdb-storage\src\txn.rs:2753:0) |
| 88,000 | 1.4% | 559 | trixdb_catalog::catalog::CatalogState::table (trixdb-catalog\src\catalog.rs:1520:0) | trixdb_engine::prepared::object_version_matches (trixdb-engine\src\prepared.rs:233:0) |
| 88,000 | 1.4% | 1,031 | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > (src\expr\arena.rs:923:0) | trixdb_compiler_port::frame::Frame::expr (trixdb-compiler-port\src\frame.rs:97:0) |
| 66,000 | 1.0% | 20,797 | trixdb_engine::execution::StatementEnv::dispatch (trixdb-engine\src\execution.rs:194:0) | trixdb_engine::session::Session::run_compiled (trixdb-engine\src\execution.rs:1373:0) |
| 65,560 | 1.0% | 6,641 | trixdb_engine::session::Session::run_compiled (trixdb-engine\src\execution.rs:1373:0) | trixdb_engine::session::Session::run_admitted (trixdb-engine\src\execution.rs:1149:0) |
| 45,540 | 0.7% | 4,373 | trixdb_storage::txn::CoordinatorState::process_batch_with_txns (trixdb-storage\src\txn.rs:1163:0) | trixdb_storage::txn::Transaction::submit_commit (trixdb-storage\src\txn.rs:2753:0) |
| 44,220 | 0.7% | 882 | trixdb_storage::txn::LockTable::acquire_impl (trixdb-storage\src\txn.rs:558:0) | trixdb_storage::txn::LockTable::acquire (trixdb-storage\src\txn.rs:457:0) |
| 44,220 | 0.7% | 3,627 | trixdb_storage::txn::LockTable::acquire_impl (trixdb-storage\src\txn.rs:560:0) | trixdb_storage::txn::LockTable::acquire (trixdb-storage\src\txn.rs:457:0) |
| 44,001 | 0.7% | 344 | enum2$<core::option::Option<ref$<str$> > >::map_or_else (core\src\option.rs:1276:0) | trixdb_engine::config::LanguageState::capture_runtime_frame (trixdb-engine\src\config.rs:414:0) |

## mysql-insert_commit

Total 84,770 allocations, 6,429 KiB (385 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 4,400 | 5.2% | 258 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:871:0) | trixdb_ir::expr::arena::BoundExpr::literal (src\expr\arena.rs:999:0) |
| 2,642 | 3.1% | 17 | trixdb_catalog::catalog::CatalogState::table (trixdb-catalog\src\catalog.rs:1520:0) | trixdb_engine::prepared::object_version_matches (trixdb-engine\src\prepared.rs:233:0) |
| 2,200 | 2.6% | 156 | trixdb_storage::txn::CoordinatorState::process_batch_with_txns (trixdb-storage\src\txn.rs:1055:0) | trixdb_storage::txn::Transaction::submit_commit (trixdb-storage\src\txn.rs:2753:0) |
| 2,200 | 2.6% | 894 | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > (src\expr\arena.rs:920:0) | trixdb_compiler_port::frame::Frame::expr (trixdb-compiler-port\src\frame.rs:97:0) |
| 2,200 | 2.6% | 86 | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > (src\expr\arena.rs:962:0) | trixdb_compiler_port::frame::Frame::expr (trixdb-compiler-port\src\frame.rs:97:0) |
| 2,200 | 2.6% | 31 | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > (src\expr\arena.rs:923:0) | trixdb_compiler_port::frame::Frame::expr (trixdb-compiler-port\src\frame.rs:97:0) |
| 1,760 | 2.1% | 66 | trixdb_storage::kv::impl$4::apply_batch (trixdb-storage\src\kv.rs:402:0) | trixdb_storage::txn::CoordinatorState::process_batch_with_txns (trixdb-storage\src\txn.rs:1113:0) |
| 1,760 | 2.1% | 620 | trixdb_engine::execution::StatementEnv::dispatch (trixdb-engine\src\execution.rs:194:0) | trixdb_engine::session::Session::run_compiled (trixdb-engine\src\execution.rs:1373:0) |
| 1,540 | 1.8% | 36 | trixdb_core::cancel::Cancel::new (trixdb-core\src\cancel.rs:73:0) | trixdb_engine::session::SessionCore::open_statement_cancel (trixdb-engine\src\session.rs:328:0) |
| 1,320 | 1.6% | 20 | trixdb_storage::txn::LockTable::acquire_impl (trixdb-storage\src\txn.rs:558:0) | trixdb_storage::txn::LockTable::acquire (trixdb-storage\src\txn.rs:457:0) |
| 1,320 | 1.6% | 20 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::validate_handle_identity (trixdb-engine\src\prepared.rs:746:0) |
| 1,320 | 1.6% | 73 | trixdb_storage::txn::CoordinatorState::process_batch_with_txns (trixdb-storage\src\txn.rs:1163:0) | trixdb_storage::txn::Transaction::submit_commit (trixdb-storage\src\txn.rs:2753:0) |
| 1,320 | 1.6% | 20 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::authorize (trixdb-engine\src\execution.rs:988:0) |
| 1,320 | 1.6% | 108 | trixdb_storage::txn::LockTable::acquire_impl (trixdb-storage\src\txn.rs:560:0) | trixdb_storage::txn::LockTable::acquire (trixdb-storage\src\txn.rs:457:0) |
| 1,320 | 1.6% | 8 | trixdb_engine::triggers::impl$5::new::closure$1 (trixdb-engine\src\triggers.rs:697:0) | enum2$<core::option::Option<ref$<trixdb_ir::ObjectVersion> > >::map (core\src\option.rs:1163:0) |

## mysql-join_group_region

Total 40,333,919 allocations, 2,271,464 KiB (183,336 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 4,998,320 | 12.4% | 266,512 | trixdb_executor::scan::impl$2::refill_index_probe::closure$2 (trixdb-executor\src\scan.rs:1941:0) | trixdb_storage::kv::impl$3::visit (trixdb-storage\src\kv.rs:330:0) |
| 4,300,000 | 10.7% | 537,500 | trixdb_executor::volcano::join::IndexedNestedLoopExec<trixdb_ir::expr::arena::BoundExpr>::key_matches_in<trixdb_ir::expr | trixdb_executor::volcano::join::impl$5::next_into::closure$2 (src\volcano\join.rs:613:0) |
| 4,300,000 | 10.7% | 39,893 | trixdb_storage::key_codec::row_prefix (trixdb-storage\src\key_codec.rs:188:0) | trixdb_rowstore::keyutil::row_key_for_pk_suffix (trixdb-rowstore\src\keyutil.rs:196:0) |
| 4,300,000 | 10.7% | 134,375 | trixdb_executor::volcano::join::IndexedNestedLoopExec<trixdb_ir::expr::arena::BoundExpr>::key_matches_in<trixdb_ir::expr | trixdb_executor::volcano::join::impl$5::next_into::closure$2 (src\volcano\join.rs:613:0) |
| 2,162,599 | 5.4% | 337,512 | trixdb_storage::key_codec::decode_row_projected_into (trixdb-storage\src\key_codec.rs:1023:0) | trixdb_rowstore::encode::decode_scanned_row_into (trixdb-rowstore\src\encode.rs:38:0) |
| 2,150,000 | 5.3% | 29,395 | trixdb_executor::scan::LazyScan::buffer_row_slice (trixdb-executor\src\scan.rs:1672:0) | trixdb_executor::scan::impl$2::refill_index_probe::closure$1::closure$0 (trixdb-executor\src\scan.rs |
| 2,150,000 | 5.3% | 268,750 | trixdb_executor::volcano::agg::impl$0::initialize::closure$5<trixdb_ir::expr::arena::BoundExpr> (src\volcano\agg.rs:446: | trixdb_executor::volcano::runtime::Executor::drain<trixdb_executor::volcano::join::IndexedNestedLoop |
| 2,150,000 | 5.3% | 10,503 | trixdb_ir::expr::arena::ExprRef::eval_ctx (src\expr\eval.rs:74:0) | trixdb_ir::expr::arena::ExprRef::eval (src\expr\eval.rs:55:0) |
| 2,150,000 | 5.3% | 18,896 | trixdb_rowstore::keyutil::index_key_pk_suffix::closure$0 (trixdb-rowstore\src\keyutil.rs:190:0) | enum2$<core::result::Result<ref$<slice2$<u8> >,enum2$<trixdb_core::error::DbError> > >::map (core\sr |
| 2,150,000 | 5.3% | 10,503 | trixdb_core::types::impl$37::clone (trixdb-core\src\types.rs:327:0) | trixdb_executor::volcano::join::impl$5::next_into<trixdb_ir::expr::arena::BoundExpr> (src\volcano\jo |
| 2,150,000 | 5.3% | 27,305 | trixdb_core::collation::Collation::ascii_key (src\collation\mod.rs:723:0) | trixdb_core::collation::Collation::key (src\collation\mod.rs:706:0) |
| 871,868 | 2.2% | 76,782 | trixdb_executor::volcano::join::IndexedNestedLoopExec<trixdb_ir::expr::arena::BoundExpr>::refill_chunk<trixdb_ir::expr:: | trixdb_executor::volcano::join::impl$5::next_into<trixdb_ir::expr::arena::BoundExpr> (src\volcano\jo |
| 860,043 | 2.1% | 11,340 | trixdb_executor::inl::impl$2::open (trixdb-executor\src\inl.rs:207:0) | trixdb_executor::volcano::join::impl$5::next_into::closure$0 (src\volcano\join.rs:596:0) |
| 860,000 | 2.1% | 10,078 | trixdb_storage::key_codec::encode_key_component_into (trixdb-storage\src\key_codec.rs:0:0) | trixdb_storage::key_codec::encode_key_component (trixdb-storage\src\key_codec.rs:60:0) |
| 441,868 | 1.1% | 33,432 | trixdb_executor::volcano::join::IndexedNestedLoopExec<trixdb_ir::expr::arena::BoundExpr>::refill_chunk<trixdb_ir::expr:: | trixdb_executor::volcano::join::impl$5::next_into<trixdb_ir::expr::arena::BoundExpr> (src\volcano\jo |

## mysql-left_join_3

Total 111,892 allocations, 8,532 KiB (509 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 6,570 | 5.9% | 205 | trixdb_executor::volcano::join::IndexedNestedLoopExec<trixdb_ir::expr::arena::BoundExpr>::key_matches_in<trixdb_ir::expr | trixdb_executor::volcano::join::impl$5::next_into::closure$2 (src\volcano\join.rs:613:0) |
| 6,570 | 5.9% | 821 | trixdb_executor::volcano::join::IndexedNestedLoopExec<trixdb_ir::expr::arena::BoundExpr>::key_matches_in<trixdb_ir::expr | trixdb_executor::volcano::join::impl$5::next_into::closure$2 (src\volcano\join.rs:613:0) |
| 5,304 | 4.7% | 330 | trixdb_sql::frontend_compiler::compiled::open_join (src\frontend_compiler\compiled.rs:1303:0) | trixdb_sql::frontend_compiler::compiled::open_node (src\frontend_compiler\compiled.rs:500:0) |
| 3,960 | 3.5% | 30 | trixdb_catalog::catalog::CatalogState::table (trixdb-catalog\src\catalog.rs:1520:0) | trixdb_engine::prepared::object_version_matches (trixdb-engine\src\prepared.rs:233:0) |
| 3,205 | 2.9% | 265 | trixdb_executor::volcano::join::IndexedNestedLoopExec<trixdb_ir::expr::arena::BoundExpr>::refill_chunk<trixdb_ir::expr:: | trixdb_executor::volcano::join::impl$5::next_into<trixdb_ir::expr::arena::BoundExpr> (src\volcano\jo |
| 2,630 | 2.4% | 95 | trixdb_executor::inl::ScanInlAccess::scan (trixdb-executor\src\inl.rs:139:0) | trixdb_executor::inl::impl$2::open (trixdb-executor\src\inl.rs:207:0) |
| 2,545 | 2.3% | 137 | trixdb_executor::scan::impl$2::refill_index_probe::closure$2 (trixdb-executor\src\scan.rs:1941:0) | trixdb_storage::kv::impl$3::visit (trixdb-storage\src\kv.rs:330:0) |
| 2,412 | 2.2% | 302 | trixdb_executor::volcano::runtime::RowBuf::with_capacity (src\volcano\runtime.rs:110:0) | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExe |
| 2,410 | 2.2% | 301 | trixdb_storage::key_codec::decode_row_projected_into (trixdb-storage\src\key_codec.rs:1023:0) | trixdb_rowstore::encode::decode_scanned_row_into (trixdb-rowstore\src\encode.rs:38:0) |
| 2,190 | 2.0% | 20 | trixdb_storage::key_codec::row_prefix (trixdb-storage\src\key_codec.rs:188:0) | trixdb_rowstore::keyutil::row_key_for_pk_suffix (trixdb-rowstore\src\keyutil.rs:196:0) |
| 2,190 | 2.0% | 19 | trixdb_rowstore::keyutil::decode_exact_key_component (trixdb-rowstore\src\keyutil.rs:346:0) | trixdb_rowstore::keyutil::decode_canonical_key_component (trixdb-rowstore\src\keyutil.rs:505:0) |
| 2,190 | 2.0% | 49 | trixdb_executor::scan::impl$2::refill_rows::closure$0 (trixdb-executor\src\scan.rs:1725:0) | trixdb_storage::kv::impl$3::visit (trixdb-storage\src\kv.rs:330:0) |
| 2,190 | 2.0% | 20 | trixdb_storage::key_codec::row_prefix (trixdb-storage\src\key_codec.rs:188:0) | trixdb_executor::scan::encode_access (trixdb-executor\src\scan.rs:168:0) |
| 1,890 | 1.7% | 112 | trixdb_executor::volcano::join::IndexedNestedLoopExec<trixdb_ir::expr::arena::BoundExpr>::refill_chunk<trixdb_ir::expr:: | trixdb_executor::volcano::join::impl$5::next_into<trixdb_ir::expr::arena::BoundExpr> (src\volcano\jo |
| 1,755 | 1.6% | 151 | trixdb_executor::inl::impl$2::open (trixdb-executor\src\inl.rs:207:0) | trixdb_executor::volcano::join::impl$5::next_into::closure$0 (src\volcano\join.rs:596:0) |

## mysql-lob_read_100k

Total 13,994 allocations, 22,848 KiB (64 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 1,320 | 9.4% | 7 | trixdb_catalog::catalog::CatalogState::table (trixdb-catalog\src\catalog.rs:1520:0) | trixdb_engine::prepared::object_version_matches (trixdb-engine\src\prepared.rs:233:0) |
| 880 | 6.3% | 13 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::authorize (trixdb-engine\src\execution.rs:988:0) |
| 440 | 3.1% | 3 | trixdb_engine::result::ContextFingerprint::from_config (trixdb-engine\src\result.rs:210:0) | trixdb_engine::session::Session::authorize (trixdb-engine\src\execution.rs:988:0) |
| 440 | 3.1% | 3 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:284:0) | trixdb_engine::session::Session::authorize (trixdb-engine\src\execution.rs:988:0) |
| 440 | 3.1% | 7 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::validate_handle_identity (trixdb-engine\src\prepared.rs:746:0) |
| 440 | 3.1% | 14 | query_patterns::patterns::closure$18 (src\bin\query_patterns.rs:352:0) | query_patterns::run_pattern::closure$0 (src\bin\query_patterns.rs:825:0) |
| 440 | 3.1% | 160 | trixdb_storage::txn::Transaction::submit_commit (trixdb-storage\src\txn.rs:2706:0) | trixdb_storage::txn::Transaction::commit_with (trixdb-storage\src\txn.rs:2675:0) |
| 440 | 3.1% | 7 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::validate_handle_generation (trixdb-engine\src\prepared.rs:765:0) |
| 440 | 3.1% | 58 | trixdb_engine::session::Session::rights_on (trixdb-engine\src\execution.rs:943:0) | trixdb_engine::session::Session::authorize (trixdb-engine\src\execution.rs:1012:0) |
| 440 | 3.1% | 15 | trixdb_sql::frontend_compiler::direct::try_execute_direct_point (src\frontend_compiler\direct.rs:1652:0) | trixdb_sql::frontend_compiler::direct::execute_txn (src\frontend_compiler\direct.rs:1464:0) |
| 230 | 1.6% | 5 | trixdb_sql::query::impl$2::open (trixdb-sql\src\query.rs:169:0) | trixdb_engine::execution::StatementEnv::dispatch (trixdb-engine\src\execution.rs:186:0) |
| 223 | 1.6% | 16 | trixdb_sql::fulltext::SqlFulltextSource::new (trixdb-sql\src\fulltext.rs:48:0) | trixdb_sql::frontend_compiler::ReadContext::of_query (src\frontend_compiler\mod.rs:265:0) |
| 221 | 1.6% | 38 | trixdb_engine::config::LanguageState::mysql_env (trixdb-engine\src\config.rs:390:0) | trixdb_engine::config::LanguageState::capture_runtime_frame (trixdb-engine\src\config.rs:436:0) |
| 221 | 1.6% | 10 | trixdb_ir::mysql::Env::new (src\mysql\mod.rs:788:0) | trixdb_engine::config::LanguageState::mysql_env (trixdb-engine\src\config.rs:383:0) |
| 221 | 1.6% | 2 | enum2$<core::option::Option<ref$<str$> > >::map_or_else (core\src\option.rs:1276:0) | trixdb_engine::config::LanguageState::capture_runtime_frame (trixdb-engine\src\config.rs:414:0) |

## mysql-pk_point

Total 15,280 allocations, 951 KiB (69 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 1,320 | 8.6% | 10 | trixdb_catalog::catalog::CatalogState::table (trixdb-catalog\src\catalog.rs:1520:0) | trixdb_engine::prepared::object_version_matches (trixdb-engine\src\prepared.rs:233:0) |
| 1,100 | 7.2% | 59 | trixdb_sql::frontend_compiler::direct::try_execute_direct_point (src\frontend_compiler\direct.rs:1652:0) | trixdb_sql::frontend_compiler::direct::execute_txn (src\frontend_compiler\direct.rs:1464:0) |
| 880 | 5.8% | 13 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::authorize (trixdb-engine\src\execution.rs:988:0) |
| 440 | 2.9% | 3 | trixdb_engine::result::ContextFingerprint::from_config (trixdb-engine\src\result.rs:210:0) | trixdb_engine::session::Session::authorize (trixdb-engine\src\execution.rs:988:0) |
| 440 | 2.9% | 3 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:284:0) | trixdb_engine::session::Session::authorize (trixdb-engine\src\execution.rs:988:0) |
| 440 | 2.9% | 4 | trixdb_storage::key_codec::PostcardValueCursor::value (trixdb-storage\src\key_codec.rs:1328:0) | trixdb_storage::key_codec::decode_v2_column (trixdb-storage\src\key_codec.rs:812:0) |
| 440 | 2.9% | 7 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::validate_handle_identity (trixdb-engine\src\prepared.rs:746:0) |
| 440 | 2.9% | 160 | trixdb_storage::txn::Transaction::submit_commit (trixdb-storage\src\txn.rs:2706:0) | trixdb_storage::txn::Transaction::commit_with (trixdb-storage\src\txn.rs:2675:0) |
| 440 | 2.9% | 7 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::validate_handle_generation (trixdb-engine\src\prepared.rs:765:0) |
| 440 | 2.9% | 20 | query_patterns::patterns::closure$0 (src\bin\query_patterns.rs:145:0) | query_patterns::run_pattern::closure$0 (src\bin\query_patterns.rs:825:0) |
| 440 | 2.9% | 58 | trixdb_engine::session::Session::rights_on (trixdb-engine\src\execution.rs:943:0) | trixdb_engine::session::Session::authorize (trixdb-engine\src\execution.rs:1012:0) |
| 230 | 1.5% | 5 | trixdb_sql::query::impl$2::open (trixdb-sql\src\query.rs:169:0) | trixdb_engine::execution::StatementEnv::dispatch (trixdb-engine\src\execution.rs:186:0) |
| 223 | 1.5% | 16 | trixdb_sql::fulltext::SqlFulltextSource::new (trixdb-sql\src\fulltext.rs:48:0) | trixdb_sql::frontend_compiler::ReadContext::of_query (src\frontend_compiler\mod.rs:265:0) |
| 221 | 1.4% | 38 | trixdb_engine::config::LanguageState::mysql_env (trixdb-engine\src\config.rs:390:0) | trixdb_engine::config::LanguageState::capture_runtime_frame (trixdb-engine\src\config.rs:436:0) |
| 221 | 1.4% | 10 | trixdb_ir::mysql::Env::new (src\mysql\mod.rs:788:0) | trixdb_engine::config::LanguageState::mysql_env (trixdb-engine\src\config.rs:383:0) |

## mysql-pk_range_100

Total 78,114 allocations, 9,588 KiB (355 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 22,220 | 28.4% | 2,083 | trixdb_executor::volcano::runtime::RowBuf::with_capacity (src\volcano\runtime.rs:110:0) | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExe |
| 14,080 | 18.0% | 2,200 | trixdb_storage::key_codec::RawV2Row::decode_into (trixdb-storage\src\key_codec.rs:788:0) | trixdb_executor::scan::decode_accepted (trixdb-executor\src\scan.rs:965:0) |
| 1,989 | 2.5% | 138 | trixdb_sql::frontend_compiler::compiled::open_node (src\frontend_compiler\compiled.rs:601:0) | trixdb_sql::frontend_compiler::compiled::open_clauses (src\frontend_compiler\compiled.rs:338:0) |
| 1,799 | 2.3% | 107 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:871:0) | trixdb_ir::expr::arena::BoundExpr::literal (src\expr\arena.rs:999:0) |
| 1,374 | 1.8% | 81 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:871:0) | trixdb_ir::expr::arena::BoundExpr::column (src\expr\arena.rs:1033:0) |
| 1,326 | 1.7% | 76 | trixdb_sql::frontend_compiler::compiled::open_scan (src\frontend_compiler\compiled.rs:1047:0) | trixdb_sql::frontend_compiler::compiled::open_node (src\frontend_compiler\compiled.rs:433:0) |
| 1,320 | 1.7% | 8 | trixdb_catalog::catalog::CatalogState::table (trixdb-catalog\src\catalog.rs:1520:0) | trixdb_engine::prepared::object_version_matches (trixdb-engine\src\prepared.rs:233:0) |
| 1,320 | 1.7% | 1,299 | trixdb_executor::scan::LazyScan::refill_rows (trixdb-executor\src\scan.rs:1745:0) | trixdb_executor::scan::LazyScan::next_row_into (trixdb-executor\src\scan.rs:1355:0) |
| 1,105 | 1.4% | 7 | trixdb_core::types::impl$41::clone (trixdb-core\src\types.rs:452:0) | trixdb_sql::frontend_compiler::compiled::open_selection (src\frontend_compiler\compiled.rs:1140:0) |
| 1,100 | 1.4% | 1,279 | trixdb_executor::scan::impl$2::refill_rows::closure$0 (trixdb-executor\src\scan.rs:1724:0) | trixdb_storage::kv::impl$3::visit (trixdb-storage\src\kv.rs:330:0) |
| 884 | 1.1% | 46 | trixdb_sql::frontend_compiler::compiled::open_clauses (src\frontend_compiler\compiled.rs:384:0) | trixdb_sql::frontend_compiler::compiled::open_query (src\frontend_compiler\compiled.rs:281:0) |
| 884 | 1.1% | 46 | trixdb_sql::frontend_compiler::compiled::open_clauses (src\frontend_compiler\compiled.rs:341:0) | trixdb_sql::frontend_compiler::compiled::open_query (src\frontend_compiler\compiled.rs:281:0) |
| 880 | 1.1% | 13 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::authorize (trixdb-engine\src\execution.rs:988:0) |
| 880 | 1.1% | 18 | trixdb_executor::scan::LazyScan::refill_rows (trixdb-executor\src\scan.rs:1747:0) | trixdb_executor::scan::LazyScan::next_row_into (trixdb-executor\src\scan.rs:1355:0) |
| 880 | 1.1% | 10 | trixdb_storage::key_codec::encode_key_component_into (trixdb-storage\src\key_codec.rs:0:0) | trixdb_storage::key_codec::encode_key_component (trixdb-storage\src\key_codec.rs:60:0) |

## mysql-scalar_subquery

Total 566,210 allocations, 37,666 KiB (2,574 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 74,800 | 13.2% | 2,694 | trixdb_sql::subquery_runner::impl$2::scalar (trixdb-sql\src\subquery_runner.rs:226:0) | trixdb_executor::operators::filter::impl$6::eval_slot (src\operators\filter.rs:307:0) |
| 43,726 | 7.7% | 406 | trixdb_storage::key_codec::row_prefix (trixdb-storage\src\key_codec.rs:188:0) | trixdb_rowstore::keyutil::row_key_for_pk_suffix (trixdb-rowstore\src\keyutil.rs:196:0) |
| 27,505 | 4.9% | 1,572 | trixdb_sql::frontend_compiler::compiled::open_scan (src\frontend_compiler\compiled.rs:1047:0) | trixdb_sql::frontend_compiler::compiled::open_node (src\frontend_compiler\compiled.rs:433:0) |
| 22,884 | 4.0% | 142 | trixdb_core::types::impl$41::clone (trixdb-core\src\types.rs:452:0) | trixdb_sql::frontend_compiler::compiled::open_selection (src\frontend_compiler\compiled.rs:1140:0) |
| 22,000 | 3.9% | 357 | trixdb_executor::scan::LazyScan::scan_each (trixdb-executor\src\scan.rs:1496:0) | trixdb_executor::scan::impl$5::drain (trixdb-executor\src\scan.rs:2124:0) |
| 21,863 | 3.9% | 192 | trixdb_rowstore::keyutil::index_key_pk_suffix::closure$0 (trixdb-rowstore\src\keyutil.rs:190:0) | enum2$<core::result::Result<ref$<slice2$<u8> >,enum2$<trixdb_core::error::DbError> > >::map (core\sr |
| 19,415 | 3.4% | 1,139 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:871:0) | trixdb_ir::expr::arena::BoundExpr::literal (src\expr\arena.rs:999:0) |
| 18,480 | 3.3% | 217 | trixdb_storage::key_codec::encode_key_component_into (trixdb-storage\src\key_codec.rs:0:0) | trixdb_storage::key_codec::encode_key_component (trixdb-storage\src\key_codec.rs:60:0) |
| 13,200 | 2.3% | 232 | trixdb_executor::scan::encode_access (trixdb-executor\src\scan.rs:207:0) | trixdb_executor::scan::LazyScan::new (trixdb-executor\src\scan.rs:1191:0) |
| 9,463 | 1.7% | 370 | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > (src\expr\arena.rs:962:0) | trixdb_compiler_port::frame::Frame::expr (trixdb-compiler-port\src\frame.rs:97:0) |
| 9,463 | 1.7% | 222 | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > (src\expr\arena.rs:923:0) | trixdb_compiler_port::frame::Frame::expr (trixdb-compiler-port\src\frame.rs:97:0) |
| 9,463 | 1.7% | 373 | trixdb_sql::frontend_compiler::compiled::open_clauses (src\frontend_compiler\compiled.rs:341:0) | trixdb_sql::frontend_compiler::compiled::open_query (src\frontend_compiler\compiled.rs:281:0) |
| 9,463 | 1.7% | 4,436 | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > (src\expr\arena.rs:920:0) | trixdb_compiler_port::frame::Frame::expr (trixdb-compiler-port\src\frame.rs:97:0) |
| 9,242 | 1.6% | 1,281 | trixdb_ir::expr::arena::ExprRef::to_expr (src\expr\arena.rs:605:0) | trixdb_sql::frontend_compiler::compiled::open_selection (src\frontend_compiler\compiled.rs:1138:0) |
| 8,800 | 1.6% | 116 | trixdb_storage::key_codec::index_prefix (trixdb-storage\src\key_codec.rs:250:0) | trixdb_executor::scan::encode_access (trixdb-executor\src\scan.rs:196:0) |

## mysql-secondary_eq

Total 21,850 allocations, 1,707 KiB (99 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 2,640 | 12.1% | 200 | trixdb_sql::frontend_compiler::direct::execute_txn (src\frontend_compiler\direct.rs:1477:0) | trixdb_sql::query::impl$2::open (trixdb-sql\src\query.rs:175:0) |
| 1,360 | 6.2% | 128 | trixdb_executor::volcano::runtime::RowBuf::with_capacity (src\volcano\runtime.rs:110:0) | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::index_range::IndexRangeExec<t |
| 1,320 | 6.0% | 8 | trixdb_catalog::catalog::CatalogState::table (trixdb-catalog\src\catalog.rs:1520:0) | trixdb_engine::prepared::object_version_matches (trixdb-engine\src\prepared.rs:233:0) |
| 1,140 | 5.2% | 6 | trixdb_storage::key_codec::PostcardValueCursor::value (trixdb-storage\src\key_codec.rs:1328:0) | trixdb_storage::key_codec::decode_v2_column (trixdb-storage\src\key_codec.rs:812:0) |
| 1,140 | 5.2% | 107 | trixdb_sql::frontend_compiler::direct::project_row_vals (src\frontend_compiler\direct.rs:1280:0) | trixdb_executor::index_range::impl$1::refill::closure$0<trixdb_sql::frontend_compiler::direct::Direc |
| 880 | 4.0% | 13 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::authorize (trixdb-engine\src\execution.rs:988:0) |
| 440 | 2.0% | 20 | query_patterns::patterns::closure$3 (src\bin\query_patterns.rs:179:0) | query_patterns::run_pattern::closure$0 (src\bin\query_patterns.rs:825:0) |
| 440 | 2.0% | 3 | trixdb_engine::result::ContextFingerprint::from_config (trixdb-engine\src\result.rs:210:0) | trixdb_engine::session::Session::authorize (trixdb-engine\src\execution.rs:988:0) |
| 440 | 2.0% | 3 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:284:0) | trixdb_engine::session::Session::authorize (trixdb-engine\src\execution.rs:988:0) |
| 440 | 2.0% | 7 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::validate_handle_identity (trixdb-engine\src\prepared.rs:746:0) |
| 440 | 2.0% | 6 | trixdb_executor::index_range::impl$0::bind::closure$3 (trixdb-executor\src\index_range.rs:89:0) | trixdb_executor::index_range::IndexWalk::bind (trixdb-executor\src\index_range.rs:95:0) |
| 440 | 2.0% | 160 | trixdb_storage::txn::Transaction::submit_commit (trixdb-storage\src\txn.rs:2706:0) | trixdb_storage::txn::Transaction::commit_with (trixdb-storage\src\txn.rs:2675:0) |
| 440 | 2.0% | 7 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::validate_handle_generation (trixdb-engine\src\prepared.rs:765:0) |
| 440 | 2.0% | 58 | trixdb_engine::session::Session::rights_on (trixdb-engine\src\execution.rs:943:0) | trixdb_engine::session::Session::authorize (trixdb-engine\src\execution.rs:1012:0) |
| 230 | 1.1% | 5 | trixdb_sql::query::impl$2::open (trixdb-sql\src\query.rs:169:0) | trixdb_engine::execution::StatementEnv::dispatch (trixdb-engine\src\execution.rs:186:0) |

## mysql-top_n_sort

Total 471,162 allocations, 53,641 KiB (2,142 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 120,120 | 25.5% | 22,522 | trixdb_executor::operators::filter::impl$4::next_into (src\operators\filter.rs:175:0) | trixdb_executor::operators::sort::SortExec::initialize (src\operators\sort.rs:646:0) |
| 99,000 | 21.0% | 15,469 | trixdb_storage::key_codec::decode_row_projected_into (trixdb-storage\src\key_codec.rs:1023:0) | trixdb_rowstore::encode::decode_scanned_row_into (trixdb-rowstore\src\encode.rs:38:0) |
| 86,680 | 18.4% | 1,778 | trixdb_executor::scan::LazyScan::refill_rows (trixdb-executor\src\scan.rs:1747:0) | trixdb_executor::scan::LazyScan::next_row_into (trixdb-executor\src\scan.rs:1355:0) |
| 43,560 | 9.2% | 2,722 | trixdb_storage::memory_tree::Tree::scan (trixdb-storage\src\memory_tree.rs:227:0) | trixdb_storage::kv::impl$3::visit (trixdb-storage\src\kv.rs:329:0) |
| 43,560 | 9.2% | 213 | trixdb_storage::memory_tree::Tree::scan (trixdb-storage\src\memory_tree.rs:236:0) | trixdb_storage::kv::impl$3::visit (trixdb-storage\src\kv.rs:329:0) |
| 43,560 | 9.2% | 213 | trixdb_executor::scan::LazyScan::refill_rows (trixdb-executor\src\scan.rs:1698:0) | trixdb_executor::scan::LazyScan::next_row_into (trixdb-executor\src\scan.rs:1355:0) |
| 2,420 | 0.5% | 151 | trixdb_executor::volcano::runtime::RowBuf::with_capacity (src\volcano\runtime.rs:110:0) | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::LimitExec> |
| 1,768 | 0.4% | 122 | trixdb_sql::frontend_compiler::compiled::open_node (src\frontend_compiler\compiled.rs:601:0) | trixdb_sql::frontend_compiler::compiled::open_clauses (src\frontend_compiler\compiled.rs:338:0) |
| 1,540 | 0.3% | 25 | trixdb_core::types::impl$41::clone (trixdb-core\src\types.rs:452:0) | trixdb_executor::operators::sort::SortExec::new (src\operators\sort.rs:515:0) |
| 1,540 | 0.3% | 5,239 | trixdb_executor::scan::impl$2::refill_rows::closure$0 (trixdb-executor\src\scan.rs:1724:0) | trixdb_storage::kv::impl$3::visit (trixdb-storage\src\kv.rs:330:0) |
| 1,540 | 0.3% | 2,619 | trixdb_executor::scan::LazyScan::refill_rows (trixdb-executor\src\scan.rs:1745:0) | trixdb_executor::scan::LazyScan::next_row_into (trixdb-executor\src\scan.rs:1355:0) |
| 1,326 | 0.3% | 76 | trixdb_sql::frontend_compiler::compiled::open_scan (src\frontend_compiler\compiled.rs:1047:0) | trixdb_sql::frontend_compiler::compiled::open_node (src\frontend_compiler\compiled.rs:433:0) |
| 1,320 | 0.3% | 688 | trixdb_executor::operators::sort::SortExec::initialize (src\operators\sort.rs:646:0) | trixdb_executor::operators::sort::impl$7::next_into (src\operators\sort.rs:786:0) |
| 1,320 | 0.3% | 8 | trixdb_catalog::catalog::CatalogState::table (trixdb-catalog\src\catalog.rs:1520:0) | trixdb_engine::prepared::object_version_matches (trixdb-engine\src\prepared.rs:233:0) |
| 892 | 0.2% | 52 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:871:0) | trixdb_ir::expr::arena::BoundExpr::column (src\expr\arena.rs:1033:0) |

## mysql-upsert_commit

Total 29,076 allocations, 2,235 KiB (132 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 880 | 3.0% | 6 | trixdb_catalog::catalog::CatalogState::table (trixdb-catalog\src\catalog.rs:1520:0) | trixdb_engine::prepared::object_version_matches (trixdb-engine\src\prepared.rs:233:0) |
| 880 | 3.0% | 87 | query_patterns::patterns::closure$24 (src\bin\query_patterns.rs:466:0) | query_patterns::run_pattern::closure$0 (src\bin\query_patterns.rs:825:0) |
| 660 | 2.3% | 208 | trixdb_engine::execution::StatementEnv::dispatch (trixdb-engine\src\execution.rs:194:0) | trixdb_engine::session::Session::run_compiled (trixdb-engine\src\execution.rs:1373:0) |
| 660 | 2.3% | 43 | trixdb_engine::upsert::apply (trixdb-engine\src\upsert.rs:43:0) | trixdb_engine::dml::insert_tracked (trixdb-engine\src\dml.rs:1296:0) |
| 660 | 2.3% | 15 | trixdb_core::cancel::Cancel::new (trixdb-core\src\cancel.rs:73:0) | trixdb_engine::session::SessionCore::open_statement_cancel (trixdb-engine\src\session.rs:328:0) |
| 444 | 1.5% | 26 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:871:0) | trixdb_ir::expr::arena::BoundExpr::literal (src\expr\arena.rs:999:0) |
| 441 | 1.5% | 3 | enum2$<core::option::Option<ref$<str$> > >::map_or_else (core\src\option.rs:1276:0) | trixdb_engine::config::LanguageState::capture_runtime_frame (trixdb-engine\src\config.rs:414:0) |
| 441 | 1.5% | 76 | trixdb_engine::config::LanguageState::mysql_env (trixdb-engine\src\config.rs:390:0) | trixdb_engine::config::LanguageState::capture_runtime_frame (trixdb-engine\src\config.rs:436:0) |
| 441 | 1.5% | 21 | trixdb_ir::mysql::Env::new (src\mysql\mod.rs:788:0) | trixdb_engine::config::LanguageState::mysql_env (trixdb-engine\src\config.rs:383:0) |
| 440 | 1.5% | 15 | trixdb_storage::kv::impl$4::apply_batch (trixdb-storage\src\kv.rs:402:0) | trixdb_storage::txn::CoordinatorState::process_batch_with_txns (trixdb-storage\src\txn.rs:1113:0) |
| 440 | 1.5% | 4 | trixdb_storage::txn::LockTable::acquire_impl (trixdb-storage\src\txn.rs:558:0) | trixdb_storage::txn::LockTable::acquire (trixdb-storage\src\txn.rs:457:0) |
| 440 | 1.5% | 7 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::validate_handle_identity (trixdb-engine\src\prepared.rs:746:0) |
| 440 | 1.5% | 31 | trixdb_storage::txn::CoordinatorState::process_batch_with_txns (trixdb-storage\src\txn.rs:1163:0) | trixdb_storage::txn::Transaction::submit_commit (trixdb-storage\src\txn.rs:2753:0) |
| 440 | 1.5% | 6 | trixdb_storage::txn::CoordinatorState::process_batch_with_txns (trixdb-storage\src\txn.rs:1055:0) | trixdb_storage::txn::Transaction::submit_commit (trixdb-storage\src\txn.rs:2753:0) |
| 440 | 1.5% | 36 | trixdb_storage::txn::LockTable::acquire_impl (trixdb-storage\src\txn.rs:560:0) | trixdb_storage::txn::LockTable::acquire (trixdb-storage\src\txn.rs:457:0) |

## oracle-group_by_status

Total 23,425,495 allocations, 822,927 KiB (106,480 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 5,850,000 | 25.0% | 29,674 | trixdb_storage::key_codec::PostcardValueCursor::value (trixdb-storage\src\key_codec.rs:1328:0) | trixdb_storage::key_codec::decode_v2_column (trixdb-storage\src\key_codec.rs:812:0) |
| 5,850,000 | 25.0% | 731,250 | trixdb_executor::volcano::agg::impl$0::initialize::closure$5<trixdb_ir::expr::arena::BoundExpr> (src\volcano\agg.rs:446: | trixdb_executor::operators::filter::impl$11::drain::closure$0 (src\operators\filter.rs:456:0) |
| 5,850,000 | 25.0% | 29,674 | trixdb_ir::expr::arena::ExprRef::eval_ctx (src\expr\eval.rs:74:0) | trixdb_ir::expr::arena::ExprRef::eval (src\expr\eval.rs:55:0) |
| 5,850,000 | 25.0% | 29,674 | enum2$<trixdb_executor::volcano::runtime::KeyDomain>::coerce (src\volcano\runtime.rs:365:0) | trixdb_executor::volcano::runtime::coerce_key_row::closure$0 (src\volcano\runtime.rs:383:0) |
| 1,298 | 0.0% | 93 | trixdb_sql::frontend_compiler::compiled::open_node::closure$9 (src\frontend_compiler\compiled.rs:575:0) | trixdb_sql::frontend_compiler::compiled::Opened::wrap<trixdb_sql::frontend_compiler::compiled::open_ |
| 1,170 | 0.0% | 19 | trixdb_core::types::impl$41::clone (trixdb-core\src\types.rs:452:0) | trixdb_executor::operators::sort::SortExec::new (src\operators\sort.rs:515:0) |
| 1,170 | 0.0% | 256 | trixdb_executor::volcano::agg::HashAggregateExec<trixdb_ir::expr::arena::BoundExpr>::initialize<trixdb_ir::expr::arena:: | trixdb_executor::volcano::agg::impl$2::next_into<trixdb_ir::expr::arena::BoundExpr> (src\volcano\agg |
| 954 | 0.0% | 56 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:871:0) | trixdb_ir::expr::arena::BoundExpr::column (src\expr\arena.rs:1033:0) |
| 819 | 0.0% | 67 | trixdb_executor::volcano::agg::impl$0::initialize::closure$5<trixdb_ir::expr::arena::BoundExpr> (src\volcano\agg.rs:466: | trixdb_executor::operators::filter::impl$11::drain::closure$0 (src\operators\filter.rs:456:0) |
| 708 | 0.0% | 41 | trixdb_sql::frontend_compiler::compiled::open_scan (src\frontend_compiler\compiled.rs:1047:0) | trixdb_sql::frontend_compiler::compiled::open_node (src\frontend_compiler\compiled.rs:433:0) |
| 702 | 0.0% | 88 | trixdb_executor::volcano::runtime::RowBuf::with_capacity (src\volcano\runtime.rs:110:0) | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExe |
| 590 | 0.0% | 34 | trixdb_sql::frontend_compiler::compiled::open_clauses (src\frontend_compiler\compiled.rs:384:0) | trixdb_sql::frontend_compiler::compiled::open_query (src\frontend_compiler\compiled.rs:281:0) |
| 590 | 0.0% | 4 | trixdb_core::types::impl$41::clone (trixdb-core\src\types.rs:452:0) | trixdb_sql::frontend_compiler::compiled::open_selection (src\frontend_compiler\compiled.rs:1166:0) |
| 590 | 0.0% | 34 | trixdb_sql::frontend_compiler::compiled::open_clauses (src\frontend_compiler\compiled.rs:341:0) | trixdb_sql::frontend_compiler::compiled::open_query (src\frontend_compiler\compiled.rs:281:0) |
| 590 | 0.0% | 34 | trixdb_sql::frontend_compiler::compiled::open_clauses (src\frontend_compiler\compiled.rs:369:0) | trixdb_sql::frontend_compiler::compiled::open_query (src\frontend_compiler\compiled.rs:281:0) |

## oracle-in_list_10

Total 74,860 allocations, 7,847 KiB (340 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 9,952 | 13.3% | 1,030 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:871:0) | trixdb_ir::expr::arena::BoundExpr::assemble (src\expr\arena.rs:840:0) |
| 8,842 | 11.8% | 518 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:871:0) | trixdb_ir::expr::arena::BoundExpr::literal (src\expr\arena.rs:999:0) |
| 5,550 | 7.4% | 772 | trixdb_ir::expr::arena::ExprRef::to_expr (src\expr\arena.rs:605:0) | trixdb_dialect_oracle::typing::complete_tree<trixdb_dialect_oracle::typing::RuntimeHost> (trixdb-dia |
| 4,884 | 6.5% | 286 | trixdb_ir::expr::arena::ExprRef::to_expr (src\expr\arena.rs:605:0) | trixdb_dialect_oracle::typing::complete_tree::closure$0 (trixdb-dialect-oracle\src\typing.rs:501:0) |
| 4,400 | 5.9% | 825 | trixdb_storage::key_codec::decode_row_v2_complement_into (trixdb-storage\src\key_codec.rs:891:0) | trixdb_executor::scan::decode_accepted (trixdb-executor\src\scan.rs:998:0) |
| 2,423 | 3.2% | 57 | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > (src\expr\arena.rs:923:0) | trixdb_compiler_port::frame::Frame::expr (trixdb-compiler-port\src\frame.rs:89:0) |
| 2,423 | 3.2% | 1,137 | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > (src\expr\arena.rs:920:0) | trixdb_compiler_port::frame::Frame::expr (trixdb-compiler-port\src\frame.rs:89:0) |
| 2,423 | 3.2% | 95 | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > (src\expr\arena.rs:962:0) | trixdb_compiler_port::frame::Frame::expr (trixdb-compiler-port\src\frame.rs:89:0) |
| 2,420 | 3.2% | 77 | trixdb_executor::scan::LazyScan::begin_partition (trixdb-executor\src\scan.rs:1390:0) | trixdb_executor::scan::LazyScan::next_row_into (trixdb-executor\src\scan.rs:1352:0) |
| 2,420 | 3.2% | 151 | trixdb_executor::volcano::runtime::RowBuf::with_capacity (src\volcano\runtime.rs:110:0) | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExe |
| 2,200 | 2.9% | 34 | trixdb_storage::key_codec::row_key (trixdb-storage\src\key_codec.rs:151:0) | trixdb_executor::scan::encode_access::closure$0 (trixdb-executor\src\scan.rs:153:0) |
| 1,105 | 1.5% | 59 | trixdb_sql::frontend_compiler::compiled::open_scan (src\frontend_compiler\compiled.rs:1047:0) | trixdb_sql::frontend_compiler::compiled::open_node (src\frontend_compiler\compiled.rs:433:0) |
| 896 | 1.2% | 51 | trixdb_ir::expr::arena::BoundExpr::assemble (src\expr\arena.rs:844:0) | trixdb_ir::expr::arena::BoundExpr::in_list<trixdb_ir::expr::arena::BoundExpr> (src\expr\arena.rs:111 |
| 888 | 1.2% | 50 | trixdb_ir::expr::arena::BoundExpr::assemble (src\expr\arena.rs:844:0) | trixdb_ir::expr::arena::ExprRef::try_rebuild<trixdb_dialect_oracle::typing::complete_tree::closure_e |
| 884 | 1.2% | 4 | trixdb_core::types::impl$41::clone (trixdb-core\src\types.rs:452:0) | trixdb_sql::frontend_compiler::compiled::open_selection (src\frontend_compiler\compiled.rs:1140:0) |

## oracle-insert_100_commit

Total 2,396,241 allocations, 159,186 KiB (10,892 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 176,000 | 7.3% | 10,312 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:871:0) | trixdb_ir::expr::arena::BoundExpr::literal (src\expr\arena.rs:999:0) |
| 88,000 | 3.7% | 3,427 | trixdb_storage::kv::impl$4::apply_batch (trixdb-storage\src\kv.rs:402:0) | trixdb_storage::txn::CoordinatorState::process_batch_with_txns (trixdb-storage\src\txn.rs:1113:0) |
| 88,000 | 3.7% | 559 | trixdb_catalog::catalog::CatalogState::table (trixdb-catalog\src\catalog.rs:1520:0) | trixdb_engine::prepared::object_version_matches (trixdb-engine\src\prepared.rs:233:0) |
| 88,000 | 3.7% | 3,438 | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > (src\expr\arena.rs:962:0) | trixdb_compiler_port::frame::Frame::expr (trixdb-compiler-port\src\frame.rs:89:0) |
| 88,000 | 3.7% | 1,837 | trixdb_storage::txn::CoordinatorState::process_batch_with_txns (trixdb-storage\src\txn.rs:1055:0) | trixdb_storage::txn::Transaction::submit_commit (trixdb-storage\src\txn.rs:2753:0) |
| 88,000 | 3.7% | 1,031 | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > (src\expr\arena.rs:923:0) | trixdb_compiler_port::frame::Frame::expr (trixdb-compiler-port\src\frame.rs:89:0) |
| 88,000 | 3.7% | 34,375 | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > (src\expr\arena.rs:920:0) | trixdb_compiler_port::frame::Frame::expr (trixdb-compiler-port\src\frame.rs:89:0) |
| 65,560 | 2.7% | 6,641 | trixdb_engine::session::Session::run_compiled (trixdb-engine\src\execution.rs:1373:0) | trixdb_engine::session::Session::run_admitted (trixdb-engine\src\execution.rs:1149:0) |
| 45,540 | 1.9% | 4,411 | trixdb_storage::txn::CoordinatorState::process_batch_with_txns (trixdb-storage\src\txn.rs:1163:0) | trixdb_storage::txn::Transaction::submit_commit (trixdb-storage\src\txn.rs:2753:0) |
| 44,220 | 1.8% | 920 | trixdb_storage::txn::LockTable::acquire_impl (trixdb-storage\src\txn.rs:558:0) | trixdb_storage::txn::LockTable::acquire (trixdb-storage\src\txn.rs:457:0) |
| 44,220 | 1.8% | 3,627 | trixdb_storage::txn::LockTable::acquire_impl (trixdb-storage\src\txn.rs:560:0) | trixdb_storage::txn::LockTable::acquire (trixdb-storage\src\txn.rs:457:0) |
| 44,001 | 1.8% | 344 | enum2$<core::option::Option<ref$<str$> > >::map_or_else (core\src\option.rs:1276:0) | trixdb_engine::config::LanguageState::capture_runtime_frame (trixdb-engine\src\config.rs:414:0) |
| 44,000 | 1.8% | 919 | trixdb_engine::execution::lock_new_writes (trixdb-engine\src\execution.rs:722:0) | trixdb_engine::session::Session::run_compiled (trixdb-engine\src\execution.rs:1373:0) |
| 44,000 | 1.8% | 666 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::validate_handle_identity (trixdb-engine\src\prepared.rs:746:0) |
| 44,000 | 1.8% | 919 | trixdb_storage::txn::impl$15::statement_new_keys::closure$0::closure$1 (trixdb-storage\src\txn.rs:2226:0) | enum2$<core::option::Option<tuple$<ref$<tuple$<u64,alloc::vec::Vec<u8,alloc::alloc::Global> > >,ref$ |

## oracle-insert_commit

Total 72,529 allocations, 5,228 KiB (330 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 4,400 | 6.1% | 258 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:871:0) | trixdb_ir::expr::arena::BoundExpr::literal (src\expr\arena.rs:999:0) |
| 2,642 | 3.6% | 17 | trixdb_catalog::catalog::CatalogState::table (trixdb-catalog\src\catalog.rs:1520:0) | trixdb_engine::prepared::object_version_matches (trixdb-engine\src\prepared.rs:233:0) |
| 2,200 | 3.0% | 154 | trixdb_storage::txn::CoordinatorState::process_batch_with_txns (trixdb-storage\src\txn.rs:1055:0) | trixdb_storage::txn::Transaction::submit_commit (trixdb-storage\src\txn.rs:2753:0) |
| 2,200 | 3.0% | 31 | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > (src\expr\arena.rs:923:0) | trixdb_compiler_port::frame::Frame::expr (trixdb-compiler-port\src\frame.rs:89:0) |
| 2,200 | 3.0% | 894 | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > (src\expr\arena.rs:920:0) | trixdb_compiler_port::frame::Frame::expr (trixdb-compiler-port\src\frame.rs:89:0) |
| 2,200 | 3.0% | 86 | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > (src\expr\arena.rs:962:0) | trixdb_compiler_port::frame::Frame::expr (trixdb-compiler-port\src\frame.rs:89:0) |
| 1,760 | 2.4% | 65 | trixdb_storage::kv::impl$4::apply_batch (trixdb-storage\src\kv.rs:402:0) | trixdb_storage::txn::CoordinatorState::process_batch_with_txns (trixdb-storage\src\txn.rs:1113:0) |
| 1,320 | 1.8% | 19 | trixdb_storage::txn::LockTable::acquire_impl (trixdb-storage\src\txn.rs:558:0) | trixdb_storage::txn::LockTable::acquire (trixdb-storage\src\txn.rs:457:0) |
| 1,320 | 1.8% | 20 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::validate_handle_identity (trixdb-engine\src\prepared.rs:746:0) |
| 1,320 | 1.8% | 72 | trixdb_storage::txn::CoordinatorState::process_batch_with_txns (trixdb-storage\src\txn.rs:1163:0) | trixdb_storage::txn::Transaction::submit_commit (trixdb-storage\src\txn.rs:2753:0) |
| 1,320 | 1.8% | 20 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::authorize (trixdb-engine\src\execution.rs:988:0) |
| 1,320 | 1.8% | 108 | trixdb_storage::txn::LockTable::acquire_impl (trixdb-storage\src\txn.rs:560:0) | trixdb_storage::txn::LockTable::acquire (trixdb-storage\src\txn.rs:457:0) |
| 1,320 | 1.8% | 20 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::validate_handle_generation (trixdb-engine\src\prepared.rs:765:0) |
| 1,101 | 1.5% | 9 | enum2$<core::option::Option<ref$<str$> > >::map_or_else (core\src\option.rs:1276:0) | trixdb_engine::config::LanguageState::capture_runtime_frame (trixdb-engine\src\config.rs:414:0) |
| 1,100 | 1.5% | 26 | trixdb_core::cancel::Cancel::new (trixdb-core\src\cancel.rs:73:0) | trixdb_engine::session::SessionCore::open_statement_cancel (trixdb-engine\src\session.rs:328:0) |

## oracle-join_group_region

Total 40,332,296 allocations, 2,296,126 KiB (183,329 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 4,998,320 | 12.4% | 245,635 | trixdb_executor::scan::impl$2::refill_index_probe::closure$2 (trixdb-executor\src\scan.rs:1941:0) | trixdb_storage::kv::impl$3::visit (trixdb-storage\src\kv.rs:330:0) |
| 4,300,000 | 10.7% | 37,192 | trixdb_storage::key_codec::row_prefix (trixdb-storage\src\key_codec.rs:188:0) | trixdb_rowstore::keyutil::row_key_for_pk_suffix (trixdb-rowstore\src\keyutil.rs:196:0) |
| 4,300,000 | 10.7% | 134,375 | trixdb_executor::volcano::join::IndexedNestedLoopExec<trixdb_ir::expr::arena::BoundExpr>::key_matches_in<trixdb_ir::expr | trixdb_executor::volcano::join::impl$5::next_into::closure$2 (src\volcano\join.rs:613:0) |
| 4,300,000 | 10.7% | 537,500 | trixdb_executor::volcano::join::IndexedNestedLoopExec<trixdb_ir::expr::arena::BoundExpr>::key_matches_in<trixdb_ir::expr | trixdb_executor::volcano::join::impl$5::next_into::closure$2 (src\volcano\join.rs:613:0) |
| 2,162,599 | 5.4% | 337,512 | trixdb_storage::key_codec::decode_row_projected_into (trixdb-storage\src\key_codec.rs:1023:0) | trixdb_rowstore::encode::decode_scanned_row_into (trixdb-rowstore\src\encode.rs:38:0) |
| 2,150,000 | 5.3% | 268,750 | trixdb_executor::volcano::agg::impl$0::initialize::closure$5<trixdb_ir::expr::arena::BoundExpr> (src\volcano\agg.rs:446: | trixdb_executor::operators::filter::impl$11::drain::closure$0 (src\operators\filter.rs:456:0) |
| 2,150,000 | 5.3% | 10,503 | trixdb_core::types::impl$37::clone (trixdb-core\src\types.rs:327:0) | trixdb_executor::volcano::join::impl$5::next_into<trixdb_ir::expr::arena::BoundExpr> (src\volcano\jo |
| 2,150,000 | 5.3% | 26,694 | trixdb_executor::scan::LazyScan::buffer_row_slice (trixdb-executor\src\scan.rs:1672:0) | trixdb_executor::scan::impl$2::refill_index_probe::closure$1::closure$0 (trixdb-executor\src\scan.rs |
| 2,150,000 | 5.3% | 10,503 | trixdb_ir::expr::arena::ExprRef::eval_ctx (src\expr\eval.rs:74:0) | trixdb_ir::expr::arena::ExprRef::eval (src\expr\eval.rs:55:0) |
| 2,150,000 | 5.3% | 16,196 | trixdb_rowstore::keyutil::index_key_pk_suffix::closure$0 (trixdb-rowstore\src\keyutil.rs:190:0) | enum2$<core::result::Result<ref$<slice2$<u8> >,enum2$<trixdb_core::error::DbError> > >::map (core\sr |
| 2,150,000 | 5.3% | 10,503 | enum2$<trixdb_executor::volcano::runtime::KeyDomain>::coerce (src\volcano\runtime.rs:365:0) | trixdb_executor::volcano::runtime::coerce_key_row::closure$0 (src\volcano\runtime.rs:383:0) |
| 860,043 | 2.1% | 11,340 | trixdb_executor::inl::impl$2::open (trixdb-executor\src\inl.rs:207:0) | trixdb_executor::volcano::join::impl$5::next_into::closure$0 (src\volcano\join.rs:596:0) |
| 441,868 | 1.1% | 63,344 | trixdb_executor::volcano::join::IndexedNestedLoopExec<trixdb_ir::expr::arena::BoundExpr>::refill_chunk<trixdb_ir::expr:: | trixdb_executor::volcano::join::impl$5::next_into<trixdb_ir::expr::arena::BoundExpr> (src\volcano\jo |
| 441,868 | 1.1% | 33,432 | trixdb_executor::volcano::join::IndexedNestedLoopExec<trixdb_ir::expr::arena::BoundExpr>::refill_chunk<trixdb_ir::expr:: | trixdb_executor::volcano::join::impl$5::next_into<trixdb_ir::expr::arena::BoundExpr> (src\volcano\jo |
| 431,763 | 1.1% | 6,716 | trixdb_storage::memory_tree::Tree::scan (trixdb-storage\src\memory_tree.rs:236:0) | trixdb_storage::kv::impl$3::visit (trixdb-storage\src\kv.rs:329:0) |

## oracle-left_join_3

Total 116,088 allocations, 9,634 KiB (528 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 6,570 | 5.7% | 821 | trixdb_executor::volcano::join::IndexedNestedLoopExec<trixdb_ir::expr::arena::BoundExpr>::key_matches_in<trixdb_ir::expr | trixdb_executor::volcano::join::impl$5::next_into::closure$2 (src\volcano\join.rs:613:0) |
| 6,570 | 5.7% | 205 | trixdb_executor::volcano::join::IndexedNestedLoopExec<trixdb_ir::expr::arena::BoundExpr>::key_matches_in<trixdb_ir::expr | trixdb_executor::volcano::join::impl$5::next_into::closure$2 (src\volcano\join.rs:613:0) |
| 5,304 | 4.6% | 330 | trixdb_sql::frontend_compiler::compiled::open_join (src\frontend_compiler\compiled.rs:1303:0) | trixdb_sql::frontend_compiler::compiled::open_node (src\frontend_compiler\compiled.rs:500:0) |
| 2,873 | 2.5% | 16 | trixdb_core::types::impl$41::clone (trixdb-core\src\types.rs:452:0) | trixdb_sql::frontend_compiler::compiled::open_selection (src\frontend_compiler\compiled.rs:1166:0) |
| 2,860 | 2.5% | 15 | trixdb_core::types::impl$41::clone (trixdb-core\src\types.rs:452:0) | trixdb_executor::operators::filter::RownumExec::new (src\operators\filter.rs:400:0) |
| 2,640 | 2.3% | 20 | trixdb_catalog::catalog::CatalogState::table (trixdb-catalog\src\catalog.rs:1520:0) | trixdb_engine::prepared::object_version_matches (trixdb-engine\src\prepared.rs:233:0) |
| 2,630 | 2.3% | 95 | trixdb_executor::inl::ScanInlAccess::scan (trixdb-executor\src\inl.rs:139:0) | trixdb_executor::inl::impl$2::open (trixdb-executor\src\inl.rs:207:0) |
| 2,545 | 2.2% | 127 | trixdb_executor::scan::impl$2::refill_index_probe::closure$2 (trixdb-executor\src\scan.rs:1941:0) | trixdb_storage::kv::impl$3::visit (trixdb-storage\src\kv.rs:330:0) |
| 2,412 | 2.1% | 302 | trixdb_executor::volcano::runtime::RowBuf::with_capacity (src\volcano\runtime.rs:110:0) | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExe |
| 2,410 | 2.1% | 301 | trixdb_storage::key_codec::decode_row_projected_into (trixdb-storage\src\key_codec.rs:1023:0) | trixdb_rowstore::encode::decode_scanned_row_into (trixdb-rowstore\src\encode.rs:38:0) |
| 2,190 | 1.9% | 19 | trixdb_storage::key_codec::row_prefix (trixdb-storage\src\key_codec.rs:188:0) | trixdb_rowstore::keyutil::row_key_for_pk_suffix (trixdb-rowstore\src\keyutil.rs:196:0) |
| 2,190 | 1.9% | 40 | trixdb_executor::scan::impl$2::refill_rows::closure$0 (trixdb-executor\src\scan.rs:1725:0) | trixdb_storage::kv::impl$3::visit (trixdb-storage\src\kv.rs:330:0) |
| 2,190 | 1.9% | 19 | trixdb_storage::key_codec::row_prefix (trixdb-storage\src\key_codec.rs:188:0) | trixdb_executor::scan::encode_access (trixdb-executor\src\scan.rs:168:0) |
| 1,890 | 1.6% | 112 | trixdb_executor::volcano::join::IndexedNestedLoopExec<trixdb_ir::expr::arena::BoundExpr>::refill_chunk<trixdb_ir::expr:: | trixdb_executor::volcano::join::impl$5::next_into<trixdb_ir::expr::arena::BoundExpr> (src\volcano\jo |
| 1,890 | 1.6% | 224 | trixdb_executor::volcano::join::IndexedNestedLoopExec<trixdb_ir::expr::arena::BoundExpr>::refill_chunk<trixdb_ir::expr:: | trixdb_executor::volcano::join::impl$5::next_into<trixdb_ir::expr::arena::BoundExpr> (src\volcano\jo |

## oracle-lob_read_100k

Total 9,018 allocations, 22,368 KiB (41 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 880 | 9.8% | 5 | trixdb_catalog::catalog::CatalogState::table (trixdb-catalog\src\catalog.rs:1520:0) | trixdb_engine::prepared::object_version_matches (trixdb-engine\src\prepared.rs:233:0) |
| 440 | 4.9% | 15 | trixdb_sql::frontend_compiler::direct::try_execute_direct_point (src\frontend_compiler\direct.rs:1652:0) | trixdb_sql::frontend_compiler::direct::execute_txn (src\frontend_compiler\direct.rs:1464:0) |
| 440 | 4.9% | 7 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::validate_handle_identity (trixdb-engine\src\prepared.rs:746:0) |
| 440 | 4.9% | 14 | query_patterns::patterns::closure$18 (src\bin\query_patterns.rs:352:0) | query_patterns::run_pattern::closure$0 (src\bin\query_patterns.rs:825:0) |
| 440 | 4.9% | 7 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::authorize (trixdb-engine\src\execution.rs:988:0) |
| 440 | 4.9% | 7 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::validate_handle_generation (trixdb-engine\src\prepared.rs:765:0) |
| 440 | 4.9% | 5 | trixdb_storage::key_codec::row_key_into (trixdb-storage\src\key_codec.rs:159:0) | trixdb_rowstore::encode::row_key_for_pk_values (trixdb-rowstore\src\encode.rs:237:0) |
| 220 | 2.4% | 10 | trixdb_engine::execution::StatementEnv::dispatch (trixdb-engine\src\execution.rs:186:0) | trixdb_engine::session::Session::run_compiled (trixdb-engine\src\execution.rs:1373:0) |
| 220 | 2.4% | 2 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:284:0) | trixdb_engine::session::Session::authorize (trixdb-engine\src\execution.rs:988:0) |
| 220 | 2.4% | 29 | trixdb_engine::session::Session::rights_on (trixdb-engine\src\execution.rs:943:0) | trixdb_engine::session::Session::authorize (trixdb-engine\src\execution.rs:1012:0) |
| 220 | 2.4% | 5 | trixdb_engine::session::Session::run_compiled (trixdb-engine\src\execution.rs:1373:0) | trixdb_engine::session::Session::run_admitted (trixdb-engine\src\execution.rs:1149:0) |
| 220 | 2.4% | 19 | trixdb_storage::txn::Transaction::commit_statement_frame (trixdb-storage\src\txn.rs:2663:0) | trixdb_engine::session::Session::settle (trixdb-engine\src\execution.rs:1571:0) |
| 220 | 2.4% | 10 | query_patterns::patterns::closure$18 (src\bin\query_patterns.rs:350:0) | query_patterns::run_pattern::closure$0 (src\bin\query_patterns.rs:825:0) |
| 220 | 2.4% | 2 | trixdb_engine::result::ContextFingerprint::from_config (trixdb-engine\src\result.rs:210:0) | trixdb_engine::session::Session::authorize (trixdb-engine\src\execution.rs:988:0) |
| 220 | 2.4% | 22,000 | trixdb_storage::key_codec::PostcardValueCursor::value (trixdb-storage\src\key_codec.rs:1328:0) | trixdb_storage::key_codec::decode_v2_column (trixdb-storage\src\key_codec.rs:812:0) |

## oracle-pk_point

Total 10,043 allocations, 459 KiB (46 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 1,100 | 11.0% | 59 | trixdb_sql::frontend_compiler::direct::try_execute_direct_point (src\frontend_compiler\direct.rs:1652:0) | trixdb_sql::frontend_compiler::direct::execute_txn (src\frontend_compiler\direct.rs:1464:0) |
| 880 | 8.8% | 7 | trixdb_catalog::catalog::CatalogState::table (trixdb-catalog\src\catalog.rs:1520:0) | trixdb_engine::prepared::object_version_matches (trixdb-engine\src\prepared.rs:233:0) |
| 440 | 4.4% | 4 | trixdb_storage::key_codec::PostcardValueCursor::value (trixdb-storage\src\key_codec.rs:1328:0) | trixdb_storage::key_codec::decode_v2_column (trixdb-storage\src\key_codec.rs:812:0) |
| 440 | 4.4% | 7 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::validate_handle_identity (trixdb-engine\src\prepared.rs:746:0) |
| 440 | 4.4% | 7 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::authorize (trixdb-engine\src\execution.rs:988:0) |
| 440 | 4.4% | 20 | query_patterns::patterns::closure$0 (src\bin\query_patterns.rs:145:0) | query_patterns::run_pattern::closure$0 (src\bin\query_patterns.rs:825:0) |
| 440 | 4.4% | 7 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::validate_handle_generation (trixdb-engine\src\prepared.rs:765:0) |
| 440 | 4.4% | 5 | trixdb_storage::key_codec::row_key_into (trixdb-storage\src\key_codec.rs:159:0) | trixdb_rowstore::encode::row_key_for_pk_values (trixdb-rowstore\src\encode.rs:237:0) |
| 220 | 2.2% | 10 | trixdb_engine::execution::StatementEnv::dispatch (trixdb-engine\src\execution.rs:186:0) | trixdb_engine::session::Session::run_compiled (trixdb-engine\src\execution.rs:1373:0) |
| 220 | 2.2% | 2 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:284:0) | trixdb_engine::session::Session::authorize (trixdb-engine\src\execution.rs:988:0) |
| 220 | 2.2% | 29 | trixdb_engine::session::Session::rights_on (trixdb-engine\src\execution.rs:943:0) | trixdb_engine::session::Session::authorize (trixdb-engine\src\execution.rs:1012:0) |
| 220 | 2.2% | 5 | trixdb_engine::session::Session::run_compiled (trixdb-engine\src\execution.rs:1373:0) | trixdb_engine::session::Session::run_admitted (trixdb-engine\src\execution.rs:1149:0) |
| 220 | 2.2% | 19 | trixdb_storage::txn::Transaction::commit_statement_frame (trixdb-storage\src\txn.rs:2663:0) | trixdb_engine::session::Session::settle (trixdb-engine\src\execution.rs:1571:0) |
| 220 | 2.2% | 10 | query_patterns::patterns::closure$0 (src\bin\query_patterns.rs:143:0) | query_patterns::run_pattern::closure$0 (src\bin\query_patterns.rs:825:0) |
| 220 | 2.2% | 2 | trixdb_engine::result::ContextFingerprint::from_config (trixdb-engine\src\result.rs:210:0) | trixdb_engine::session::Session::authorize (trixdb-engine\src\execution.rs:988:0) |

## oracle-pk_range_100

Total 92,245 allocations, 14,109 KiB (419 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 28,160 | 30.5% | 6,600 | trixdb_storage::key_codec::decode_row_projected_into (trixdb-storage\src\key_codec.rs:1023:0) | trixdb_rowstore::encode::decode_scanned_row_into (trixdb-rowstore\src\encode.rs:38:0) |
| 22,220 | 24.1% | 2,083 | trixdb_executor::volcano::runtime::RowBuf::with_capacity (src\volcano\runtime.rs:110:0) | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExe |
| 2,436 | 2.6% | 199 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:871:0) | trixdb_ir::expr::arena::BoundExpr::assemble (src\expr\arena.rs:840:0) |
| 2,210 | 2.4% | 157 | trixdb_sql::frontend_compiler::compiled::open_node (src\frontend_compiler\compiled.rs:601:0) | trixdb_sql::frontend_compiler::compiled::open_clauses (src\frontend_compiler\compiled.rs:338:0) |
| 1,770 | 1.9% | 104 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:871:0) | trixdb_ir::expr::arena::BoundExpr::literal (src\expr\arena.rs:999:0) |
| 1,554 | 1.7% | 147 | trixdb_ir::expr::arena::ExprRef::to_expr (src\expr\arena.rs:605:0) | trixdb_dialect_oracle::typing::complete_tree<trixdb_dialect_oracle::typing::RuntimeHost> (trixdb-dia |
| 1,337 | 1.4% | 79 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:871:0) | trixdb_ir::expr::arena::BoundExpr::column (src\expr\arena.rs:1033:0) |
| 1,332 | 1.4% | 78 | trixdb_ir::expr::arena::ExprRef::to_expr (src\expr\arena.rs:605:0) | trixdb_dialect_oracle::typing::complete_tree::closure$0 (trixdb-dialect-oracle\src\typing.rs:501:0) |
| 1,326 | 1.4% | 76 | trixdb_sql::frontend_compiler::compiled::open_scan (src\frontend_compiler\compiled.rs:1047:0) | trixdb_sql::frontend_compiler::compiled::open_node (src\frontend_compiler\compiled.rs:433:0) |
| 1,320 | 1.4% | 1,299 | trixdb_executor::scan::LazyScan::refill_rows (trixdb-executor\src\scan.rs:1745:0) | trixdb_executor::scan::LazyScan::next_row_into (trixdb-executor\src\scan.rs:1355:0) |
| 1,105 | 1.2% | 7 | trixdb_core::types::impl$41::clone (trixdb-core\src\types.rs:452:0) | trixdb_sql::frontend_compiler::compiled::open_selection (src\frontend_compiler\compiled.rs:1166:0) |
| 1,100 | 1.2% | 7 | trixdb_core::types::impl$41::clone (trixdb-core\src\types.rs:452:0) | trixdb_executor::operators::filter::RownumExec::new (src\operators\filter.rs:400:0) |
| 1,100 | 1.2% | 1,279 | trixdb_executor::scan::impl$2::refill_rows::closure$0 (trixdb-executor\src\scan.rs:1724:0) | trixdb_storage::kv::impl$3::visit (trixdb-storage\src\kv.rs:330:0) |
| 884 | 1.0% | 46 | trixdb_sql::frontend_compiler::compiled::open_clauses (src\frontend_compiler\compiled.rs:384:0) | trixdb_sql::frontend_compiler::compiled::open_query (src\frontend_compiler\compiled.rs:281:0) |
| 884 | 1.0% | 46 | trixdb_sql::frontend_compiler::compiled::open_clauses (src\frontend_compiler\compiled.rs:341:0) | trixdb_sql::frontend_compiler::compiled::open_query (src\frontend_compiler\compiled.rs:281:0) |

## oracle-scalar_subquery

Total 628,273 allocations, 51,151 KiB (2,856 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 61,600 | 9.8% | 3,128 | trixdb_sql::subquery_runner::impl$2::scalar (trixdb-sql\src\subquery_runner.rs:226:0) | trixdb_executor::operators::filter::impl$6::eval_slot (src\operators\filter.rs:307:0) |
| 43,726 | 7.0% | 378 | trixdb_storage::key_codec::row_prefix (trixdb-storage\src\key_codec.rs:188:0) | trixdb_rowstore::keyutil::row_key_for_pk_suffix (trixdb-rowstore\src\keyutil.rs:196:0) |
| 33,236 | 5.3% | 3,121 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:871:0) | trixdb_ir::expr::arena::BoundExpr::assemble (src\expr\arena.rs:840:0) |
| 27,505 | 4.4% | 1,572 | trixdb_sql::frontend_compiler::compiled::open_scan (src\frontend_compiler\compiled.rs:1047:0) | trixdb_sql::frontend_compiler::compiled::open_node (src\frontend_compiler\compiled.rs:433:0) |
| 23,554 | 3.7% | 2,554 | trixdb_ir::expr::arena::ExprRef::to_expr (src\expr\arena.rs:605:0) | trixdb_dialect_oracle::typing::complete_tree<trixdb_dialect_oracle::typing::RuntimeHost> (trixdb-dia |
| 22,884 | 3.6% | 142 | trixdb_core::types::impl$41::clone (trixdb-core\src\types.rs:452:0) | trixdb_sql::frontend_compiler::compiled::open_selection (src\frontend_compiler\compiled.rs:1166:0) |
| 22,880 | 3.6% | 142 | trixdb_core::types::impl$41::clone (trixdb-core\src\types.rs:452:0) | trixdb_executor::operators::filter::RownumExec::new (src\operators\filter.rs:400:0) |
| 22,000 | 3.5% | 339 | trixdb_executor::scan::LazyScan::scan_each (trixdb-executor\src\scan.rs:1496:0) | trixdb_executor::scan::impl$5::drain (trixdb-executor\src\scan.rs:2124:0) |
| 21,863 | 3.5% | 165 | trixdb_rowstore::keyutil::index_key_pk_suffix::closure$0 (trixdb-rowstore\src\keyutil.rs:190:0) | enum2$<core::result::Result<ref$<slice2$<u8> >,enum2$<trixdb_core::error::DbError> > >::map (core\sr |
| 19,370 | 3.1% | 1,135 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:871:0) | trixdb_ir::expr::arena::BoundExpr::literal (src\expr\arena.rs:999:0) |
| 18,932 | 3.0% | 1,109 | trixdb_ir::expr::arena::ExprRef::to_expr (src\expr\arena.rs:605:0) | trixdb_dialect_oracle::typing::complete_tree::closure$0 (trixdb-dialect-oracle\src\typing.rs:501:0) |
| 15,764 | 2.5% | 3,365 | trixdb_storage::key_codec::decode_row_projected_into (trixdb-storage\src\key_codec.rs:1023:0) | trixdb_rowstore::encode::decode_scanned_row_into (trixdb-rowstore\src\encode.rs:38:0) |
| 9,463 | 1.5% | 4,436 | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > (src\expr\arena.rs:920:0) | trixdb_compiler_port::frame::Frame::expr (trixdb-compiler-port\src\frame.rs:89:0) |
| 9,463 | 1.5% | 222 | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > (src\expr\arena.rs:923:0) | trixdb_compiler_port::frame::Frame::expr (trixdb-compiler-port\src\frame.rs:89:0) |
| 9,463 | 1.5% | 371 | trixdb_sql::frontend_compiler::compiled::open_clauses (src\frontend_compiler\compiled.rs:341:0) | trixdb_sql::frontend_compiler::compiled::open_query (src\frontend_compiler\compiled.rs:281:0) |

## oracle-secondary_eq

Total 16,329 allocations, 1,208 KiB (74 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 2,640 | 16.2% | 200 | trixdb_sql::frontend_compiler::direct::execute_txn (src\frontend_compiler\direct.rs:1477:0) | trixdb_sql::query::impl$2::open (trixdb-sql\src\query.rs:204:0) |
| 1,360 | 8.3% | 128 | trixdb_executor::volcano::runtime::RowBuf::with_capacity (src\volcano\runtime.rs:110:0) | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::index_range::IndexRangeExec<t |
| 1,140 | 7.0% | 6 | trixdb_storage::key_codec::PostcardValueCursor::value (trixdb-storage\src\key_codec.rs:1328:0) | trixdb_storage::key_codec::decode_v2_column (trixdb-storage\src\key_codec.rs:812:0) |
| 1,140 | 7.0% | 107 | trixdb_sql::frontend_compiler::direct::project_row_vals (src\frontend_compiler\direct.rs:1280:0) | trixdb_executor::index_range::impl$1::refill::closure$0<trixdb_sql::frontend_compiler::direct::Direc |
| 880 | 5.4% | 6 | trixdb_catalog::catalog::CatalogState::table (trixdb-catalog\src\catalog.rs:1520:0) | trixdb_engine::prepared::object_version_matches (trixdb-engine\src\prepared.rs:233:0) |
| 440 | 2.7% | 20 | query_patterns::patterns::closure$3 (src\bin\query_patterns.rs:179:0) | query_patterns::run_pattern::closure$0 (src\bin\query_patterns.rs:825:0) |
| 440 | 2.7% | 7 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::validate_handle_identity (trixdb-engine\src\prepared.rs:746:0) |
| 440 | 2.7% | 7 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::authorize (trixdb-engine\src\execution.rs:988:0) |
| 440 | 2.7% | 7 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::validate_handle_generation (trixdb-engine\src\prepared.rs:765:0) |
| 440 | 2.7% | 6 | trixdb_executor::index_range::impl$0::bind::closure$3 (trixdb-executor\src\index_range.rs:89:0) | trixdb_executor::index_range::IndexWalk::bind (trixdb-executor\src\index_range.rs:95:0) |
| 220 | 1.3% | 9 | trixdb_executor::index_range::IndexWalk::bind (trixdb-executor\src\index_range.rs:166:0) | trixdb_sql::frontend_compiler::direct::execute_txn (src\frontend_compiler\direct.rs:1477:0) |
| 220 | 1.3% | 2 | trixdb_engine::result::ContextFingerprint::from_config (trixdb-engine\src\result.rs:210:0) | trixdb_engine::session::Session::authorize (trixdb-engine\src\execution.rs:988:0) |
| 220 | 1.3% | 2 | trixdb_engine::cursor::QueryCursor::owned_by<trixdb_engine::engine::Engine> (trixdb-engine\src\cursor.rs:250:0) | trixdb_engine::session::Session::execution_of (trixdb-engine\src\execution.rs:1766:0) |
| 220 | 1.3% | 22 | trixdb_engine::config::LanguageState::clear_diagnostics (trixdb-engine\src\config.rs:400:0) | trixdb_engine::session::Session::start_diagnostics (trixdb-engine\src\session.rs:1524:0) |
| 220 | 1.3% | 2 | trixdb_engine::result::ContextFingerprint::from_config (trixdb-engine\src\result.rs:210:0) | trixdb_engine::session::Session::validate_handle_generation (trixdb-engine\src\prepared.rs:765:0) |

## oracle-top_n_sort

Total 570,327 allocations, 84,531 KiB (2,592 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 198,000 | 34.7% | 46,406 | trixdb_storage::key_codec::decode_row_projected_into (trixdb-storage\src\key_codec.rs:1023:0) | trixdb_rowstore::encode::decode_scanned_row_into (trixdb-rowstore\src\encode.rs:38:0) |
| 120,120 | 21.1% | 22,522 | trixdb_executor::operators::filter::impl$4::next_into (src\operators\filter.rs:175:0) | trixdb_executor::operators::sort::SortExec::initialize (src\operators\sort.rs:646:0) |
| 86,680 | 15.2% | 1,601 | trixdb_executor::scan::LazyScan::refill_rows (trixdb-executor\src\scan.rs:1747:0) | trixdb_executor::scan::LazyScan::next_row_into (trixdb-executor\src\scan.rs:1355:0) |
| 43,560 | 7.6% | 213 | trixdb_storage::memory_tree::Tree::scan (trixdb-storage\src\memory_tree.rs:236:0) | trixdb_storage::kv::impl$3::visit (trixdb-storage\src\kv.rs:329:0) |
| 43,560 | 7.6% | 2,722 | trixdb_storage::memory_tree::Tree::scan (trixdb-storage\src\memory_tree.rs:227:0) | trixdb_storage::kv::impl$3::visit (trixdb-storage\src\kv.rs:329:0) |
| 43,560 | 7.6% | 213 | trixdb_executor::scan::LazyScan::refill_rows (trixdb-executor\src\scan.rs:1698:0) | trixdb_executor::scan::LazyScan::next_row_into (trixdb-executor\src\scan.rs:1355:0) |
| 2,420 | 0.4% | 151 | trixdb_executor::volcano::runtime::RowBuf::with_capacity (src\volcano\runtime.rs:110:0) | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::LimitExec> |
| 1,989 | 0.3% | 141 | trixdb_sql::frontend_compiler::compiled::open_node (src\frontend_compiler\compiled.rs:601:0) | trixdb_sql::frontend_compiler::compiled::open_clauses (src\frontend_compiler\compiled.rs:338:0) |
| 1,760 | 0.3% | 30 | trixdb_core::types::impl$41::clone (trixdb-core\src\types.rs:452:0) | trixdb_executor::operators::sort::SortExec::new (src\operators\sort.rs:515:0) |
| 1,540 | 0.3% | 2,619 | trixdb_executor::scan::LazyScan::refill_rows (trixdb-executor\src\scan.rs:1745:0) | trixdb_executor::scan::LazyScan::next_row_into (trixdb-executor\src\scan.rs:1355:0) |
| 1,540 | 0.3% | 5,239 | trixdb_executor::scan::impl$2::refill_rows::closure$0 (trixdb-executor\src\scan.rs:1724:0) | trixdb_storage::kv::impl$3::visit (trixdb-storage\src\kv.rs:330:0) |
| 1,326 | 0.2% | 76 | trixdb_sql::frontend_compiler::compiled::open_scan (src\frontend_compiler\compiled.rs:1047:0) | trixdb_sql::frontend_compiler::compiled::open_node (src\frontend_compiler\compiled.rs:433:0) |
| 1,320 | 0.2% | 694 | trixdb_executor::operators::sort::SortExec::initialize (src\operators\sort.rs:646:0) | trixdb_executor::operators::sort::impl$7::next_into (src\operators\sort.rs:786:0) |
| 1,105 | 0.2% | 7 | trixdb_core::types::impl$41::clone (trixdb-core\src\types.rs:452:0) | trixdb_sql::frontend_compiler::compiled::open_selection (src\frontend_compiler\compiled.rs:1166:0) |
| 1,100 | 0.2% | 7 | trixdb_core::types::impl$41::clone (trixdb-core\src\types.rs:452:0) | trixdb_executor::operators::filter::RownumExec::new (src\operators\filter.rs:400:0) |

## oracle-upsert_commit

Total 60,543 allocations, 4,895 KiB (275 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 2,860 | 4.7% | 507 | trixdb_ir::expr::arena::ExprRef::to_expr (src\expr\arena.rs:605:0) | trixdb_ir::expr::fold::fold_constants::closure$0 (src\expr\fold.rs:31:0) |
| 2,209 | 3.6% | 362 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:871:0) | trixdb_ir::expr::arena::BoundExpr::assemble (src\expr\arena.rs:840:0) |
| 1,548 | 2.6% | 147 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:871:0) | trixdb_ir::expr::arena::BoundExpr::literal (src\expr\arena.rs:999:0) |
| 880 | 1.5% | 5 | trixdb_catalog::catalog::CatalogState::table (trixdb-catalog\src\catalog.rs:1520:0) | trixdb_engine::prepared::object_version_matches (trixdb-engine\src\prepared.rs:218:0) |
| 880 | 1.5% | 55 | trixdb_dialect_oracle::dictionary::OracleCursor::open (trixdb-dialect-oracle\src\dictionary.rs:1722:0) | trixdb_dialect_oracle::dictionary::impl$3::open (trixdb-dialect-oracle\src\dictionary.rs:2887:0) |
| 880 | 1.5% | 17 | trixdb_ir::expr::arena::BoundExpr::assemble (src\expr\arena.rs:844:0) | trixdb_ir::expr::arena::ExprRef::try_rebuild (src\expr\arena.rs:781:0) |
| 880 | 1.5% | 5 | trixdb_catalog::catalog::CatalogState::sequence (trixdb-catalog\src\catalog.rs:1621:0) | trixdb_engine::prepared::object_version_matches (trixdb-engine\src\prepared.rs:220:0) |
| 880 | 1.5% | 6 | trixdb_catalog::catalog::CatalogState::table (trixdb-catalog\src\catalog.rs:1520:0) | trixdb_engine::prepared::object_version_matches (trixdb-engine\src\prepared.rs:233:0) |
| 880 | 1.5% | 5 | trixdb_catalog::catalog::CatalogState::view (trixdb-catalog\src\catalog.rs:1615:0) | trixdb_engine::prepared::object_version_matches (trixdb-engine\src\prepared.rs:219:0) |
| 880 | 1.5% | 5 | trixdb_catalog::catalog::CatalogState::synonym (trixdb-catalog\src\catalog.rs:1702:0) | trixdb_engine::prepared::object_version_matches (trixdb-engine\src\prepared.rs:0:0) |
| 880 | 1.5% | 17 | trixdb_ir::expr::arena::BoundExpr::assemble<alloc::vec::Vec<trixdb_ir::expr::arena::BoundExpr,alloc::alloc::Global> > (s | trixdb_ir::expr::arena::ExprRef::try_rebuild<trixdb_ir::expr::fold::fold_constants::closure_env$0> ( |
| 880 | 1.5% | 138 | trixdb_sql::frontend_compiler::compiled::open_selection (src\frontend_compiler\compiled.rs:1166:0) | trixdb_sql::frontend_compiler::compiled::open_node (src\frontend_compiler\compiled.rs:501:0) |
| 880 | 1.5% | 28 | trixdb_sql::frontend_compiler::compiled::open_node (src\frontend_compiler\compiled.rs:601:0) | trixdb_sql::frontend_compiler::compiled::open_clauses (src\frontend_compiler\compiled.rs:338:0) |
| 880 | 1.5% | 138 | trixdb_executor::operators::filter::RownumExec::new (src\operators\filter.rs:400:0) | trixdb_executor::physical::build_node (trixdb-executor\src\physical.rs:379:0) |
| 660 | 1.1% | 95 | trixdb_ir::expr::arena::ExprRef::to_expr (src\expr\arena.rs:605:0) | trixdb_engine::dml::merge_target_keys::evaluated::closure$0 (trixdb-engine\src\dml.rs:2763:0) |
