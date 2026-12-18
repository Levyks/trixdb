# Allocation sites (dhat)
Memory backend, prepared statements, 20 warmup + 200 timed executions, heap profiled after the dataset load. Each table lists the call sites with the most allocations; `site` is the first frame outside the allocator and standard library, `via` the next distinct engine frame. Counts cover all 220 executions.

## mysql-group_by_status

Total 34,314,792 allocations, 743,181 KiB (155,976 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 16,794,960 | 48.9% | 180,390 | trixdb_core::collation::append (src\collation\mod.rs:157:0) | trixdb_core::collation::Uca::character (src\collation\mod.rs:282:0) |
| 3,500,000 | 10.2% | 17,754 | trixdb_ir::expr::arena::ExprRef::eval_ctx (src\expr\eval.rs:74:0) | trixdb_ir::expr::arena::ExprRef::eval (src\expr\eval.rs:55:0) |
| 3,500,000 | 10.2% | 437,500 | trixdb_executor::volcano::agg::impl$0::initialize::closure$5<trixdb_ir::expr::arena::BoundExpr> (src\volcano\agg.rs:446: | trixdb_executor::scan::impl$5::drain::closure$0 (trixdb-executor\src\scan.rs:2068:0) |
| 3,500,000 | 10.2% | 42,343 | trixdb_core::collation::join_levels (src\collation\mod.rs:624:0) | trixdb_core::collation::Collation::key (src\collation\mod.rs:730:0) |
| 3,500,000 | 10.2% | 45,761 | trixdb_core::collation::Collation::key (src\collation\mod.rs:705:0) | trixdb_core::collation::CollationId::sort_key (src\collation\mod.rs:557:0) |
| 3,500,000 | 10.2% | 17,754 | trixdb_storage::key_codec::PostcardValueCursor::value (trixdb-storage\src\key_codec.rs:1328:0) | trixdb_storage::key_codec::decode_v2_column (trixdb-storage\src\key_codec.rs:812:0) |
| 3,360 | 0.0% | 50 | trixdb_core::types::impl$36::fmt (trixdb-core\src\types.rs:320:0) | query_patterns::run_pattern::closure$1 (src\bin\query_patterns.rs:675:0) |
| 710 | 0.0% | 50 | trixdb_sql::frontend_compiler::compiled::open_node::closure$9 (src\frontend_compiler\compiled.rs:573:0) | trixdb_sql::frontend_compiler::compiled::Opened::wrap<trixdb_sql::frontend_compiler::compiled::open_ |
| 700 | 0.0% | 142 | trixdb_executor::volcano::agg::HashAggregateExec<trixdb_ir::expr::arena::BoundExpr>::initialize<trixdb_ir::expr::arena:: | trixdb_executor::volcano::agg::impl$2::next_into<trixdb_ir::expr::arena::BoundExpr> (src\volcano\agg |
| 630 | 0.0% | 10 | trixdb_core::types::impl$41::clone (trixdb-core\src\types.rs:452:0) | trixdb_executor::operators::sort::SortExec::new (src\operators\sort.rs:515:0) |
| 578 | 0.0% | 34 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:844:0) | trixdb_ir::expr::arena::BoundExpr::column (src\expr\arena.rs:1006:0) |
| 490 | 0.0% | 40 | trixdb_executor::volcano::agg::impl$0::initialize::closure$5<trixdb_ir::expr::arena::BoundExpr> (src\volcano\agg.rs:466: | trixdb_executor::scan::impl$5::drain::closure$0 (trixdb-executor\src\scan.rs:2068:0) |
| 426 | 0.0% | 24 | trixdb_sql::frontend_compiler::compiled::open_scan (src\frontend_compiler\compiled.rs:1039:0) | trixdb_sql::frontend_compiler::compiled::open_node (src\frontend_compiler\compiled.rs:431:0) |
| 420 | 0.0% | 3 | trixdb_catalog::catalog::CatalogState::table (trixdb-catalog\src\catalog.rs:1520:0) | trixdb_engine::prepared::object_version_matches (trixdb-engine\src\prepared.rs:233:0) |
| 420 | 0.0% | 52 | trixdb_executor::volcano::runtime::RowBuf::with_capacity (src\volcano\runtime.rs:110:0) | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExe |

## mysql-in_list_10

Total 113,907 allocations, 7,964 KiB (518 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 11,030 | 9.7% | 1,207 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:844:0) | trixdb_ir::expr::arena::BoundExpr::literal (src\expr\arena.rs:972:0) |
| 8,800 | 7.7% | 103 | trixdb_core::types::impl$36::fmt (trixdb-core\src\types.rs:320:0) | query_patterns::run_pattern::closure$1 (src\bin\query_patterns.rs:675:0) |
| 5,525 | 4.9% | 768 | trixdb_ir::expr::arena::ExprRef::to_expr (src\expr\arena.rs:578:0) | trixdb_ir::expr::fold::fold_constants::closure$0 (src\expr\fold.rs:31:0) |
| 3,757 | 3.3% | 142 | trixdb_sql::frontend_compiler::access_path::compile_node (src\frontend_compiler\access_path.rs:395:0) | trixdb_sql::frontend_compiler::access_path::compile_node (src\frontend_compiler\access_path.rs:452:0 |
| 3,757 | 3.3% | 142 | trixdb_ir::scope::impl$12::clone (trixdb-ir\src\scope.rs:95:0) | trixdb_sql::frontend_compiler::bind::bind_table_factor (src\frontend_compiler\bind.rs:4537:0) |
| 3,757 | 3.3% | 142 | trixdb_ir::scope::impl$12::clone (trixdb-ir\src\scope.rs:95:0) | trixdb_sql::frontend_compiler::bind::bind_select (src\frontend_compiler\bind.rs:1684:0) |
| 3,757 | 3.3% | 142 | trixdb_ir::scope::impl$12::clone (trixdb-ir\src\scope.rs:95:0) | trixdb_sql::frontend_compiler::bind::bind_select (src\frontend_compiler\bind.rs:1693:0) |
| 2,652 | 2.3% | 22 | trixdb_sql::frontend_compiler::needed_columns_for_table::closure$0::closure$0 (src\frontend_compiler\mod.rs:764:0) | trixdb_sql::frontend_compiler::needed_columns_for_table::closure$0 (src\frontend_compiler\mod.rs:761 |
| 2,652 | 2.3% | 22 | trixdb_sql::frontend_compiler::output_reachability_for_table::closure$0::closure$0 (src\frontend_compiler\mod.rs:739:0) | trixdb_sql::frontend_compiler::output_reachability_for_table::closure$0 (src\frontend_compiler\mod.r |
| 2,420 | 2.1% | 151 | trixdb_executor::volcano::runtime::RowBuf::with_capacity (src\volcano\runtime.rs:110:0) | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExe |
| 2,200 | 1.9% | 9 | trixdb_ir::expr::arena::BoundExpr::scalar (src\expr\arena.rs:1114:0) | trixdb_frontend_support::expr_bind::Binder::bind_literal (trixdb-frontend-support\src\expr_bind.rs:1 |
| 2,200 | 1.9% | 17 | trixdb_ir::expr::arena::BoundExpr::assemble<alloc::vec::Vec<trixdb_ir::expr::arena::BoundExpr,alloc::alloc::Global> > (s | trixdb_ir::expr::arena::BoundExpr::scalar (src\expr\arena.rs:1116:0) |
| 2,200 | 1.9% | 86 | trixdb_ir::expr::arena::BoundExpr::assemble<alloc::vec::Vec<trixdb_ir::expr::arena::BoundExpr,alloc::alloc::Global> > (s | trixdb_ir::expr::arena::BoundExpr::scalar (src\expr\arena.rs:1116:0) |
| 2,200 | 1.9% | 275 | trixdb_storage::key_codec::decode_row_v2_complement_into (trixdb-storage\src\key_codec.rs:891:0) | trixdb_executor::scan::decode_accepted (trixdb-executor\src\scan.rs:965:0) |
| 2,200 | 1.9% | 34 | trixdb_frontend_support::expr_bind::Binder::bind_literal (trixdb-frontend-support\src\expr_bind.rs:1475:0) | trixdb_frontend_support::expr_bind::Binder::bind_node (trixdb-frontend-support\src\expr_bind.rs:950: |

## mysql-insert_100_commit

Total 6,432,668 allocations, 481,420 KiB (29,239 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 2,573,120 | 40.0% | 243,497 | trixdb_storage::txn::Transaction::put (trixdb-storage\src\txn.rs:2496:0) | trixdb_rowstore::mutate::write_row_and_indexes_impl (trixdb-rowstore\src\mutate.rs:387:0) |
| 1,089,000 | 16.9% | 43,696 | trixdb_storage::kv::impl$8::clone (trixdb-storage\src\kv.rs:35:0) | trixdb_storage::txn::Transaction::put (trixdb-storage\src\txn.rs:2496:0) |
| 176,000 | 2.7% | 10,312 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:844:0) | trixdb_ir::expr::arena::BoundExpr::literal (src\expr\arena.rs:972:0) |
| 88,000 | 1.4% | 1,031 | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > (src\expr\arena.rs:896:0) | trixdb_compiler_port::frame::Frame::expr (trixdb-compiler-port\src\frame.rs:97:0) |
| 88,000 | 1.4% | 1,762 | trixdb_storage::txn::CoordinatorState::process_batch_with_txns (trixdb-storage\src\txn.rs:1055:0) | trixdb_storage::txn::Transaction::submit_commit (trixdb-storage\src\txn.rs:2753:0) |
| 88,000 | 1.4% | 559 | trixdb_catalog::catalog::CatalogState::table (trixdb-catalog\src\catalog.rs:1520:0) | trixdb_engine::prepared::object_version_matches (trixdb-engine\src\prepared.rs:233:0) |
| 88,000 | 1.4% | 3,438 | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > (src\expr\arena.rs:935:0) | trixdb_compiler_port::frame::Frame::expr (trixdb-compiler-port\src\frame.rs:97:0) |
| 88,000 | 1.4% | 3,427 | trixdb_storage::kv::impl$4::apply_batch (trixdb-storage\src\kv.rs:402:0) | trixdb_storage::txn::CoordinatorState::process_batch_with_txns (trixdb-storage\src\txn.rs:1113:0) |
| 88,000 | 1.4% | 34,375 | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > (src\expr\arena.rs:893:0) | trixdb_compiler_port::frame::Frame::expr (trixdb-compiler-port\src\frame.rs:97:0) |
| 66,000 | 1.0% | 20,797 | trixdb_engine::execution::StatementEnv::dispatch (trixdb-engine\src\execution.rs:194:0) | trixdb_engine::session::Session::run_compiled (trixdb-engine\src\execution.rs:1373:0) |
| 66,000 | 1.0% | 4,340 | query_patterns::patterns::closure$20::closure$0 (src\bin\query_patterns.rs:297:0) | query_patterns::patterns::closure$20 (src\bin\query_patterns.rs:300:0) |
| 65,560 | 1.0% | 6,641 | trixdb_engine::session::Session::run_compiled (trixdb-engine\src\execution.rs:1373:0) | trixdb_engine::session::Session::run_admitted (trixdb-engine\src\execution.rs:1149:0) |
| 45,540 | 0.7% | 4,373 | trixdb_storage::txn::CoordinatorState::process_batch_with_txns (trixdb-storage\src\txn.rs:1163:0) | trixdb_storage::txn::Transaction::submit_commit (trixdb-storage\src\txn.rs:2753:0) |
| 44,220 | 0.7% | 882 | trixdb_storage::txn::LockTable::acquire_impl (trixdb-storage\src\txn.rs:558:0) | trixdb_storage::txn::LockTable::acquire (trixdb-storage\src\txn.rs:457:0) |
| 44,220 | 0.7% | 3,627 | trixdb_storage::txn::LockTable::acquire_impl (trixdb-storage\src\txn.rs:560:0) | trixdb_storage::txn::LockTable::acquire (trixdb-storage\src\txn.rs:457:0) |

## mysql-insert_commit

Total 84,769 allocations, 6,428 KiB (385 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 4,400 | 5.2% | 258 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:844:0) | trixdb_ir::expr::arena::BoundExpr::literal (src\expr\arena.rs:972:0) |
| 2,642 | 3.1% | 17 | trixdb_catalog::catalog::CatalogState::table (trixdb-catalog\src\catalog.rs:1520:0) | trixdb_engine::prepared::object_version_matches (trixdb-engine\src\prepared.rs:233:0) |
| 2,200 | 2.6% | 31 | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > (src\expr\arena.rs:896:0) | trixdb_compiler_port::frame::Frame::expr (trixdb-compiler-port\src\frame.rs:97:0) |
| 2,200 | 2.6% | 156 | trixdb_storage::txn::CoordinatorState::process_batch_with_txns (trixdb-storage\src\txn.rs:1055:0) | trixdb_storage::txn::Transaction::submit_commit (trixdb-storage\src\txn.rs:2753:0) |
| 2,200 | 2.6% | 86 | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > (src\expr\arena.rs:935:0) | trixdb_compiler_port::frame::Frame::expr (trixdb-compiler-port\src\frame.rs:97:0) |
| 2,200 | 2.6% | 894 | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > (src\expr\arena.rs:893:0) | trixdb_compiler_port::frame::Frame::expr (trixdb-compiler-port\src\frame.rs:97:0) |
| 1,760 | 2.1% | 620 | trixdb_engine::execution::StatementEnv::dispatch (trixdb-engine\src\execution.rs:194:0) | trixdb_engine::session::Session::run_compiled (trixdb-engine\src\execution.rs:1373:0) |
| 1,760 | 2.1% | 66 | trixdb_storage::kv::impl$4::apply_batch (trixdb-storage\src\kv.rs:402:0) | trixdb_storage::txn::CoordinatorState::process_batch_with_txns (trixdb-storage\src\txn.rs:1113:0) |
| 1,540 | 1.8% | 36 | trixdb_core::cancel::Cancel::new (trixdb-core\src\cancel.rs:73:0) | trixdb_engine::session::SessionCore::open_statement_cancel (trixdb-engine\src\session.rs:328:0) |
| 1,320 | 1.6% | 20 | trixdb_storage::txn::LockTable::acquire_impl (trixdb-storage\src\txn.rs:558:0) | trixdb_storage::txn::LockTable::acquire (trixdb-storage\src\txn.rs:457:0) |
| 1,320 | 1.6% | 73 | trixdb_storage::txn::CoordinatorState::process_batch_with_txns (trixdb-storage\src\txn.rs:1163:0) | trixdb_storage::txn::Transaction::submit_commit (trixdb-storage\src\txn.rs:2753:0) |
| 1,320 | 1.6% | 8 | trixdb_engine::triggers::impl$5::new::closure$1 (trixdb-engine\src\triggers.rs:697:0) | enum2$<core::option::Option<ref$<trixdb_ir::ObjectVersion> > >::map (core\src\option.rs:1163:0) |
| 1,320 | 1.6% | 108 | trixdb_storage::txn::LockTable::acquire_impl (trixdb-storage\src\txn.rs:560:0) | trixdb_storage::txn::LockTable::acquire (trixdb-storage\src\txn.rs:457:0) |
| 1,320 | 1.6% | 20 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::validate_handle_generation (trixdb-engine\src\prepared.rs:765:0) |
| 1,320 | 1.6% | 20 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::authorize (trixdb-engine\src\execution.rs:988:0) |

## mysql-join_group_region

Total 60,759,129 allocations, 4,541,223 KiB (276,178 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 10,659,421 | 17.5% | 590,478 | trixdb_storage::kv::impl$3::scan::closure$0 (trixdb-storage\src\kv.rs:309:0) | enum2$<core::option::Option<tuple$<alloc::sync::Arc<slice2$<u8>,alloc::alloc::Global>,alloc::sync::A |
| 10,551,480 | 17.4% | 117,992 | trixdb_core::collation::append (src\collation\mod.rs:157:0) | trixdb_core::collation::Uca::character (src\collation\mod.rs:282:0) |
| 4,649,600 | 7.7% | 247,918 | trixdb_executor::scan::impl$2::refill_index_probe::closure$2 (trixdb-executor\src\scan.rs:1883:0) | trixdb_storage::kv::impl$3::visit (trixdb-storage\src\kv.rs:330:0) |
| 4,000,000 | 6.6% | 125,000 | trixdb_executor::volcano::join::IndexedNestedLoopExec<trixdb_ir::expr::arena::BoundExpr>::key_matches_in<trixdb_ir::expr | trixdb_executor::volcano::join::impl$5::next_into::closure$2 (src\volcano\join.rs:570:0) |
| 4,000,000 | 6.6% | 500,000 | trixdb_executor::volcano::join::IndexedNestedLoopExec<trixdb_ir::expr::arena::BoundExpr>::key_matches_in<trixdb_ir::expr | trixdb_executor::volcano::join::impl$5::next_into::closure$2 (src\volcano\join.rs:570:0) |
| 4,000,000 | 6.6% | 37,109 | trixdb_storage::key_codec::row_prefix (trixdb-storage\src\key_codec.rs:188:0) | trixdb_rowstore::keyutil::row_key_for_pk_suffix (trixdb-rowstore\src\keyutil.rs:188:0) |
| 2,011,720 | 3.3% | 313,965 | trixdb_storage::key_codec::decode_row_projected_into (trixdb-storage\src\key_codec.rs:1023:0) | trixdb_rowstore::encode::decode_scanned_row_into (trixdb-rowstore\src\encode.rs:38:0) |
| 2,000,000 | 3.3% | 17,578 | trixdb_rowstore::keyutil::index_key_pk_suffix::closure$0 (trixdb-rowstore\src\keyutil.rs:182:0) | enum2$<core::result::Result<ref$<slice2$<u8> >,enum2$<trixdb_core::error::DbError> > >::map (core\sr |
| 2,000,000 | 3.3% | 250,000 | trixdb_executor::volcano::agg::impl$0::initialize::closure$5<trixdb_ir::expr::arena::BoundExpr> (src\volcano\agg.rs:446: | trixdb_executor::volcano::runtime::Executor::drain<trixdb_executor::volcano::join::IndexedNestedLoop |
| 2,000,000 | 3.3% | 25,400 | trixdb_core::collation::Collation::key (src\collation\mod.rs:705:0) | trixdb_core::collation::CollationId::sort_key (src\collation\mod.rs:557:0) |
| 2,000,000 | 3.3% | 23,447 | trixdb_core::collation::join_levels (src\collation\mod.rs:624:0) | trixdb_core::collation::Collation::key (src\collation\mod.rs:730:0) |
| 2,000,000 | 3.3% | 9,770 | trixdb_core::types::impl$37::clone (trixdb-core\src\types.rs:327:0) | trixdb_executor::volcano::join::impl$5::next_into<trixdb_ir::expr::arena::BoundExpr> (src\volcano\jo |
| 2,000,000 | 3.3% | 27,344 | trixdb_executor::scan::LazyScan::buffer_row_slice (trixdb-executor\src\scan.rs:1614:0) | trixdb_executor::scan::impl$2::refill_index_probe::closure$1::closure$0 (trixdb-executor\src\scan.rs |
| 2,000,000 | 3.3% | 9,770 | trixdb_ir::expr::arena::ExprRef::eval_ctx (src\expr\eval.rs:74:0) | trixdb_ir::expr::arena::ExprRef::eval (src\expr\eval.rs:55:0) |
| 811,040 | 1.3% | 71,425 | trixdb_executor::volcano::join::IndexedNestedLoopExec<trixdb_ir::expr::arena::BoundExpr>::refill_chunk<trixdb_ir::expr:: | trixdb_executor::volcano::join::impl$5::next_into<trixdb_ir::expr::arena::BoundExpr> (src\volcano\jo |

## mysql-left_join_3

Total 19,187,368 allocations, 4,236,459 KiB (87,215 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 18,599,752 | 96.9% | 2,518,715 | trixdb_storage::key_codec::decode_row_projected_into (trixdb-storage\src\key_codec.rs:1023:0) | trixdb_rowstore::encode::decode_scanned_row_into (trixdb-rowstore\src\encode.rs:38:0) |
| 146,072 | 0.8% | 4,277 | trixdb_executor::scan::LazyScan::refill_rows (trixdb-executor\src\scan.rs:1689:0) | trixdb_executor::scan::LazyScan::next_row_into (trixdb-executor\src\scan.rs:1320:0) |
| 73,408 | 0.4% | 358 | trixdb_executor::scan::LazyScan::refill_rows (trixdb-executor\src\scan.rs:1640:0) | trixdb_executor::scan::LazyScan::next_row_into (trixdb-executor\src\scan.rs:1320:0) |
| 73,408 | 0.4% | 358 | trixdb_storage::memory_tree::Tree::scan (trixdb-storage\src\memory_tree.rs:236:0) | trixdb_storage::kv::impl$3::visit (trixdb-storage\src\kv.rs:329:0) |
| 73,408 | 0.4% | 4,588 | trixdb_storage::memory_tree::Tree::scan (trixdb-storage\src\memory_tree.rs:227:0) | trixdb_storage::kv::impl$3::visit (trixdb-storage\src\kv.rs:329:0) |
| 11,500 | 0.1% | 421 | trixdb_ir::scope::impl$12::clone (trixdb-ir\src\scope.rs:95:0) | trixdb_sql::frontend_compiler::bind::bind_table_with_joins (src\frontend_compiler\bind.rs:3801:0) |
| 11,250 | 0.1% | 421 | trixdb_sql::frontend_compiler::bind::bind_table_with_joins (src\frontend_compiler\bind.rs:3914:0) | trixdb_sql::frontend_compiler::bind::bind_select (src\frontend_compiler\bind.rs:1608:0) |
| 7,776 | 0.0% | 81 | trixdb_core::types::impl$36::fmt (trixdb-core\src\types.rs:320:0) | query_patterns::run_pattern::closure$1 (src\bin\query_patterns.rs:675:0) |
| 7,750 | 0.0% | 51 | trixdb_sql::frontend_compiler::output_reachability_for_table::closure$0::closure$0 (src\frontend_compiler\mod.rs:739:0) | trixdb_sql::frontend_compiler::output_reachability_for_table::closure$0 (src\frontend_compiler\mod.r |
| 7,125 | 0.0% | 39 | trixdb_ir::scope::impl$1::column_meta::closure$1 (trixdb-ir\src\scope.rs:226:0) | enum2$<core::option::Option<ref$<trixdb_ir::scope::ScopeColumn> > >::map (core\src\option.rs:1163:0) |
| 7,000 | 0.0% | 698 | trixdb_ir::scope::Scope::merge (trixdb-ir\src\scope.rs:151:0) | trixdb_sql::frontend_compiler::bind::bind_right_join_candidate (src\frontend_compiler\bind.rs:3597:0 |
| 7,000 | 0.0% | 698 | trixdb_ir::scope::Scope::merge (trixdb-ir\src\scope.rs:151:0) | trixdb_sql::frontend_compiler::bind::bind_table_with_joins (src\frontend_compiler\bind.rs:3809:0) |
| 6,875 | 0.0% | 248 | trixdb_ir::scope::impl$12::clone (trixdb-ir\src\scope.rs:95:0) | trixdb_sql::frontend_compiler::bind::bind_table_factor (src\frontend_compiler\bind.rs:4537:0) |
| 6,750 | 0.0% | 40 | trixdb_sql::frontend_compiler::needed_columns_for_table::closure$0::closure$0 (src\frontend_compiler\mod.rs:764:0) | trixdb_sql::frontend_compiler::needed_columns_for_table::closure$0 (src\frontend_compiler\mod.rs:761 |
| 6,625 | 0.0% | 248 | trixdb_sql::frontend_compiler::access_path::compile_node (src\frontend_compiler\access_path.rs:395:0) | trixdb_sql::frontend_compiler::access_path::compile_node (src\frontend_compiler\access_path.rs:452:0 |

## mysql-lob_read_100k

Total 64,736 allocations, 92,030 KiB (294 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 2,210 | 3.4% | 242 | trixdb_ir::expr::arena::ExprRef::to_expr (src\expr\arena.rs:578:0) | trixdb_ir::expr::fold::fold_constants::closure$0 (src\expr\fold.rs:31:0) |
| 2,209 | 3.4% | 242 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:844:0) | trixdb_ir::expr::arena::BoundExpr::literal (src\expr\arena.rs:972:0) |
| 1,989 | 3.1% | 66 | trixdb_sql::frontend_compiler::access_path::compile_node (src\frontend_compiler\access_path.rs:395:0) | trixdb_sql::frontend_compiler::access_path::compile_node (src\frontend_compiler\access_path.rs:452:0 |
| 1,989 | 3.1% | 66 | trixdb_ir::scope::impl$12::clone (trixdb-ir\src\scope.rs:95:0) | trixdb_sql::frontend_compiler::bind::bind_table_factor (src\frontend_compiler\bind.rs:4537:0) |
| 1,989 | 3.1% | 66 | trixdb_ir::scope::impl$12::clone (trixdb-ir\src\scope.rs:95:0) | trixdb_sql::frontend_compiler::bind::bind_select (src\frontend_compiler\bind.rs:1684:0) |
| 1,989 | 3.1% | 66 | trixdb_ir::scope::impl$12::clone (trixdb-ir\src\scope.rs:95:0) | trixdb_sql::frontend_compiler::bind::bind_select (src\frontend_compiler\bind.rs:1693:0) |
| 1,768 | 2.7% | 216 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:844:0) | trixdb_ir::expr::arena::BoundExpr::column (src\expr\arena.rs:1006:0) |
| 1,320 | 2.0% | 7 | trixdb_catalog::catalog::CatalogState::table (trixdb-catalog\src\catalog.rs:1520:0) | trixdb_engine::prepared::object_version_matches (trixdb-engine\src\prepared.rs:233:0) |
| 889 | 1.4% | 3 | trixdb_dialect_mysql::naming::normalize_ident (trixdb-dialect-mysql\src\naming.rs:15:0) | enum2$<trixdb_sql::dialect::Frontend>::normalize_ident (trixdb-sql\src\parser.rs:196:0) |
| 884 | 1.4% | 17 | trixdb_ir::expr::arena::BoundExpr::assemble<alloc::vec::Vec<trixdb_ir::expr::arena::BoundExpr,alloc::alloc::Global> > (s | trixdb_ir::expr::arena::ExprRef::try_rebuild<trixdb_ir::expr::fold::fold_constants::closure_env$0> ( |
| 884 | 1.4% | 5 | trixdb_ir::expr::arena::impl$27::clone (src\expr\arena.rs:68:0) | trixdb_ir::expr::arena::ExprRef::to_expr (src\expr\arena.rs:578:0) |
| 884 | 1.4% | 17 | trixdb_ir::expr::arena::BoundExpr::assemble<array$<trixdb_ir::expr::arena::BoundExpr,2> > (src\expr\arena.rs:817:0) | trixdb_ir::expr::arena::BoundExpr::binary (src\expr\arena.rs:1054:0) |
| 880 | 1.4% | 13 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::authorize (trixdb-engine\src\execution.rs:988:0) |
| 880 | 1.4% | 66,011 | trixdb_core::types::impl$36::fmt (trixdb-core\src\types.rs:320:0) | query_patterns::run_pattern::closure$1 (src\bin\query_patterns.rs:675:0) |
| 663 | 1.0% | 21 | trixdb_ir::scope::Scope::resolve (trixdb-ir\src\scope.rs:190:0) | trixdb_frontend_support::expr_bind::Binder::bind_identifier (trixdb-frontend-support\src\expr_bind.r |

## mysql-pk_point

Total 86,962 allocations, 5,173 KiB (395 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 3,757 | 4.3% | 142 | trixdb_sql::frontend_compiler::access_path::compile_node (src\frontend_compiler\access_path.rs:395:0) | trixdb_sql::frontend_compiler::access_path::compile_node (src\frontend_compiler\access_path.rs:452:0 |
| 3,757 | 4.3% | 142 | trixdb_ir::scope::impl$12::clone (trixdb-ir\src\scope.rs:95:0) | trixdb_sql::frontend_compiler::bind::bind_table_factor (src\frontend_compiler\bind.rs:4537:0) |
| 3,757 | 4.3% | 142 | trixdb_ir::scope::impl$12::clone (trixdb-ir\src\scope.rs:95:0) | trixdb_sql::frontend_compiler::bind::bind_select (src\frontend_compiler\bind.rs:1684:0) |
| 3,757 | 4.3% | 142 | trixdb_ir::scope::impl$12::clone (trixdb-ir\src\scope.rs:95:0) | trixdb_sql::frontend_compiler::bind::bind_select (src\frontend_compiler\bind.rs:1693:0) |
| 3,094 | 3.6% | 294 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:844:0) | trixdb_ir::expr::arena::BoundExpr::column (src\expr\arena.rs:1006:0) |
| 2,210 | 2.5% | 242 | trixdb_ir::expr::arena::ExprRef::to_expr (src\expr\arena.rs:578:0) | trixdb_ir::expr::fold::fold_constants::closure$0 (src\expr\fold.rs:31:0) |
| 2,209 | 2.5% | 242 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:844:0) | trixdb_ir::expr::arena::BoundExpr::literal (src\expr\arena.rs:972:0) |
| 2,003 | 2.3% | 28 | trixdb_core::types::impl$36::fmt (trixdb-core\src\types.rs:320:0) | query_patterns::run_pattern::closure$1 (src\bin\query_patterns.rs:675:0) |
| 1,552 | 1.8% | 7 | trixdb_dialect_mysql::naming::normalize_ident (trixdb-dialect-mysql\src\naming.rs:15:0) | enum2$<trixdb_sql::dialect::Frontend>::normalize_ident (trixdb-sql\src\parser.rs:196:0) |
| 1,326 | 1.5% | 41 | trixdb_ir::scope::Scope::resolve (trixdb-ir\src\scope.rs:190:0) | trixdb_frontend_support::expr_bind::Binder::bind_identifier (trixdb-frontend-support\src\expr_bind.r |
| 1,326 | 1.5% | 41 | trixdb_ir::scope::Scope::resolve (trixdb-ir\src\scope.rs:177:0) | trixdb_frontend_support::expr_bind::Binder::bind_identifier (trixdb-frontend-support\src\expr_bind.r |
| 1,326 | 1.5% | 11 | trixdb_frontend_support::expr_bind::Binder::column_read (trixdb-frontend-support\src\expr_bind.rs:1239:0) | trixdb_frontend_support::expr_bind::Binder::bind_identifier (trixdb-frontend-support\src\expr_bind.r |
| 1,320 | 1.5% | 10 | trixdb_catalog::catalog::CatalogState::table (trixdb-catalog\src\catalog.rs:1520:0) | trixdb_engine::prepared::object_version_matches (trixdb-engine\src\prepared.rs:233:0) |
| 1,105 | 1.3% | 59 | trixdb_sql::frontend_compiler::access_path::compile_table_scan (src\frontend_compiler\access_path.rs:531:0) | trixdb_sql::frontend_compiler::access_path::compile_node (src\frontend_compiler\access_path.rs:209:0 |
| 1,105 | 1.3% | 59 | trixdb_sql::frontend_compiler::compiled::open_node (src\frontend_compiler\compiled.rs:599:0) | trixdb_sql::frontend_compiler::compiled::open_clauses (src\frontend_compiler\compiled.rs:336:0) |

## mysql-pk_range_100

Total 284,411 allocations, 15,077 KiB (1,293 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 131,962 | 46.4% | 1,546 | trixdb_core::types::impl$36::fmt (trixdb-core\src\types.rs:320:0) | query_patterns::run_pattern::closure$1 (src\bin\query_patterns.rs:675:0) |
| 22,220 | 7.8% | 2,083 | trixdb_executor::volcano::runtime::RowBuf::with_capacity (src\volcano\runtime.rs:110:0) | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExe |
| 14,080 | 5.0% | 2,200 | trixdb_storage::key_codec::RawV2Row::decode_into (trixdb-storage\src\key_codec.rs:788:0) | trixdb_executor::scan::decode_accepted (trixdb-executor\src\scan.rs:932:0) |
| 4,641 | 1.6% | 176 | trixdb_sql::frontend_compiler::access_path::compile_node (src\frontend_compiler\access_path.rs:395:0) | trixdb_sql::frontend_compiler::access_path::compile_node (src\frontend_compiler\access_path.rs:452:0 |
| 4,641 | 1.6% | 176 | trixdb_ir::scope::impl$12::clone (trixdb-ir\src\scope.rs:95:0) | trixdb_sql::frontend_compiler::bind::bind_table_factor (src\frontend_compiler\bind.rs:4537:0) |
| 4,641 | 1.6% | 176 | trixdb_ir::scope::impl$12::clone (trixdb-ir\src\scope.rs:95:0) | trixdb_sql::frontend_compiler::bind::bind_select (src\frontend_compiler\bind.rs:1684:0) |
| 4,641 | 1.6% | 176 | trixdb_ir::scope::impl$12::clone (trixdb-ir\src\scope.rs:95:0) | trixdb_sql::frontend_compiler::bind::bind_select (src\frontend_compiler\bind.rs:1693:0) |
| 4,415 | 1.6% | 483 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:844:0) | trixdb_ir::expr::arena::BoundExpr::literal (src\expr\arena.rs:972:0) |
| 3,978 | 1.4% | 233 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:844:0) | trixdb_ir::expr::arena::BoundExpr::column (src\expr\arena.rs:1006:0) |
| 3,094 | 1.1% | 294 | trixdb_ir::expr::arena::ExprRef::to_expr (src\expr\arena.rs:578:0) | trixdb_ir::expr::fold::fold_constants::closure$0 (src\expr\fold.rs:31:0) |
| 2,652 | 0.9% | 20 | trixdb_sql::frontend_compiler::needed_columns_for_table::closure$0::closure$0 (src\frontend_compiler\mod.rs:764:0) | trixdb_sql::frontend_compiler::needed_columns_for_table::closure$0 (src\frontend_compiler\mod.rs:761 |
| 2,652 | 0.9% | 20 | trixdb_sql::frontend_compiler::output_reachability_for_table::closure$0::closure$0 (src\frontend_compiler\mod.rs:739:0) | trixdb_sql::frontend_compiler::output_reachability_for_table::closure$0 (src\frontend_compiler\mod.r |
| 1,989 | 0.7% | 138 | trixdb_sql::frontend_compiler::compiled::open_node (src\frontend_compiler\compiled.rs:599:0) | trixdb_sql::frontend_compiler::compiled::open_clauses (src\frontend_compiler\compiled.rs:336:0) |
| 1,989 | 0.7% | 138 | trixdb_sql::frontend_compiler::access_path::compile_node (src\frontend_compiler\access_path.rs:458:0) | trixdb_sql::frontend_compiler::access_path::compile_block (src\frontend_compiler\access_path.rs:61:0 |
| 1,331 | 0.5% | 6 | trixdb_dialect_mysql::naming::normalize_ident (trixdb-dialect-mysql\src\naming.rs:15:0) | enum2$<trixdb_sql::dialect::Frontend>::normalize_ident (trixdb-sql\src\parser.rs:196:0) |

## mysql-scalar_subquery

Total 711,018 allocations, 52,885 KiB (3,232 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 74,800 | 10.5% | 2,694 | trixdb_sql::subquery_runner::impl$2::scalar (trixdb-sql\src\subquery_runner.rs:223:0) | trixdb_executor::operators::filter::impl$6::eval_slot (src\operators\filter.rs:307:0) |
| 27,505 | 3.9% | 1,572 | trixdb_sql::frontend_compiler::compiled::open_scan (src\frontend_compiler\compiled.rs:1039:0) | trixdb_sql::frontend_compiler::compiled::open_node (src\frontend_compiler\compiled.rs:431:0) |
| 22,884 | 3.2% | 142 | trixdb_core::types::impl$41::clone (trixdb-core\src\types.rs:452:0) | trixdb_sql::frontend_compiler::compiled::open_selection (src\frontend_compiler\compiled.rs:1132:0) |
| 22,000 | 3.1% | 146 | trixdb_executor::scan::LazyScan::scan_each (trixdb-executor\src\scan.rs:1441:0) | trixdb_executor::scan::impl$5::drain (trixdb-executor\src\scan.rs:2063:0) |
| 17,515 | 2.5% | 205 | trixdb_core::types::impl$36::fmt (trixdb-core\src\types.rs:320:0) | query_patterns::run_pattern::closure$1 (src\bin\query_patterns.rs:675:0) |
| 14,144 | 2.0% | 84 | trixdb_sql::frontend_compiler::needed_columns_for_table::closure$0::closure$0 (src\frontend_compiler\mod.rs:764:0) | trixdb_sql::frontend_compiler::needed_columns_for_table::closure$0 (src\frontend_compiler\mod.rs:761 |
| 14,144 | 2.0% | 84 | trixdb_sql::frontend_compiler::output_reachability_for_table::closure$0::closure$0 (src\frontend_compiler\mod.rs:739:0) | trixdb_sql::frontend_compiler::output_reachability_for_table::closure$0 (src\frontend_compiler\mod.r |
| 13,215 | 1.9% | 999 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:844:0) | trixdb_ir::expr::arena::BoundExpr::literal (src\expr\arena.rs:972:0) |
| 13,039 | 1.8% | 476 | trixdb_ir::scope::impl$12::clone (trixdb-ir\src\scope.rs:95:0) | trixdb_sql::frontend_compiler::bind::bind_select (src\frontend_compiler\bind.rs:1684:0) |
| 13,039 | 1.8% | 476 | trixdb_ir::scope::impl$12::clone (trixdb-ir\src\scope.rs:95:0) | trixdb_sql::frontend_compiler::bind::bind_table_factor (src\frontend_compiler\bind.rs:4537:0) |
| 13,039 | 1.8% | 476 | trixdb_ir::scope::impl$12::clone (trixdb-ir\src\scope.rs:95:0) | trixdb_sql::frontend_compiler::bind::bind_select (src\frontend_compiler\bind.rs:1693:0) |
| 9,463 | 1.3% | 373 | trixdb_sql::frontend_compiler::compiled::open_clauses (src\frontend_compiler\compiled.rs:339:0) | trixdb_sql::frontend_compiler::compiled::open_query (src\frontend_compiler\compiled.rs:279:0) |
| 9,303 | 1.3% | 26 | trixdb_dialect_mysql::naming::normalize_ident (trixdb-dialect-mysql\src\naming.rs:15:0) | enum2$<trixdb_sql::dialect::Frontend>::normalize_ident (trixdb-sql\src\parser.rs:196:0) |
| 9,242 | 1.3% | 1,281 | trixdb_ir::expr::arena::ExprRef::to_expr (src\expr\arena.rs:578:0) | trixdb_sql::frontend_compiler::compiled::open_selection (src\frontend_compiler\compiled.rs:1130:0) |
| 8,800 | 1.2% | 275 | trixdb_executor::volcano::runtime::RowBuf::with_capacity (src\volcano\runtime.rs:110:0) | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::volcano::agg::HashAggregateEx |

## mysql-secondary_eq

Total 108,954 allocations, 5,794 KiB (495 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 7,518 | 6.9% | 101 | trixdb_core::types::impl$36::fmt (trixdb-core\src\types.rs:320:0) | query_patterns::run_pattern::closure$1 (src\bin\query_patterns.rs:675:0) |
| 4,641 | 4.3% | 176 | trixdb_sql::frontend_compiler::access_path::compile_node (src\frontend_compiler\access_path.rs:395:0) | trixdb_sql::frontend_compiler::access_path::compile_node (src\frontend_compiler\access_path.rs:452:0 |
| 4,641 | 4.3% | 176 | trixdb_ir::scope::impl$12::clone (trixdb-ir\src\scope.rs:95:0) | trixdb_sql::frontend_compiler::bind::bind_table_factor (src\frontend_compiler\bind.rs:4537:0) |
| 4,641 | 4.3% | 176 | trixdb_ir::scope::impl$12::clone (trixdb-ir\src\scope.rs:95:0) | trixdb_sql::frontend_compiler::bind::bind_select (src\frontend_compiler\bind.rs:1684:0) |
| 4,641 | 4.3% | 176 | trixdb_ir::scope::impl$12::clone (trixdb-ir\src\scope.rs:95:0) | trixdb_sql::frontend_compiler::bind::bind_select (src\frontend_compiler\bind.rs:1693:0) |
| 2,652 | 2.4% | 268 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:844:0) | trixdb_ir::expr::arena::BoundExpr::column (src\expr\arena.rs:1006:0) |
| 2,645 | 2.4% | 142 | trixdb_executor::scan::impl$2::refill_index_probe::closure$2 (trixdb-executor\src\scan.rs:1883:0) | trixdb_storage::kv::impl$3::visit (trixdb-storage\src\kv.rs:330:0) |
| 2,280 | 2.1% | 21 | trixdb_storage::key_codec::row_prefix (trixdb-storage\src\key_codec.rs:188:0) | trixdb_rowstore::keyutil::row_key_for_pk_suffix (trixdb-rowstore\src\keyutil.rs:188:0) |
| 2,210 | 2.0% | 242 | trixdb_ir::expr::arena::ExprRef::to_expr (src\expr\arena.rs:578:0) | trixdb_ir::expr::fold::fold_constants::closure$0 (src\expr\fold.rs:31:0) |
| 2,209 | 2.0% | 242 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:844:0) | trixdb_ir::expr::arena::BoundExpr::literal (src\expr\arena.rs:972:0) |
| 1,360 | 1.2% | 128 | trixdb_executor::volcano::runtime::RowBuf::with_capacity (src\volcano\runtime.rs:110:0) | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExe |
| 1,331 | 1.2% | 9 | trixdb_dialect_mysql::naming::normalize_ident (trixdb-dialect-mysql\src\naming.rs:15:0) | enum2$<trixdb_sql::dialect::Frontend>::normalize_ident (trixdb-sql\src\parser.rs:196:0) |
| 1,326 | 1.2% | 10 | trixdb_sql::frontend_compiler::needed_columns_for_table::closure$0::closure$0 (src\frontend_compiler\mod.rs:764:0) | trixdb_sql::frontend_compiler::needed_columns_for_table::closure$0 (src\frontend_compiler\mod.rs:761 |
| 1,326 | 1.2% | 76 | trixdb_sql::frontend_compiler::access_path::compile_table_scan (src\frontend_compiler\access_path.rs:531:0) | trixdb_sql::frontend_compiler::access_path::compile_node (src\frontend_compiler\access_path.rs:209:0 |
| 1,326 | 1.2% | 76 | trixdb_sql::frontend_compiler::bind::bind_select (src\frontend_compiler\bind.rs:1681:0) | trixdb_sql::frontend_compiler::bind::bind_query_typed (src\frontend_compiler\bind.rs:419:0) |

## mysql-top_n_sort

Total 479,961 allocations, 53,744 KiB (2,182 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 120,120 | 25.0% | 22,522 | trixdb_executor::operators::filter::impl$4::next_into (src\operators\filter.rs:175:0) | trixdb_executor::operators::sort::SortExec::initialize (src\operators\sort.rs:646:0) |
| 99,000 | 20.6% | 15,469 | trixdb_storage::key_codec::decode_row_projected_into (trixdb-storage\src\key_codec.rs:1023:0) | trixdb_rowstore::encode::decode_scanned_row_into (trixdb-rowstore\src\encode.rs:38:0) |
| 86,680 | 18.1% | 1,778 | trixdb_executor::scan::LazyScan::refill_rows (trixdb-executor\src\scan.rs:1689:0) | trixdb_executor::scan::LazyScan::next_row_into (trixdb-executor\src\scan.rs:1320:0) |
| 43,560 | 9.1% | 213 | trixdb_executor::scan::LazyScan::refill_rows (trixdb-executor\src\scan.rs:1640:0) | trixdb_executor::scan::LazyScan::next_row_into (trixdb-executor\src\scan.rs:1320:0) |
| 43,560 | 9.1% | 2,722 | trixdb_storage::memory_tree::Tree::scan (trixdb-storage\src\memory_tree.rs:227:0) | trixdb_storage::kv::impl$3::visit (trixdb-storage\src\kv.rs:329:0) |
| 43,560 | 9.1% | 213 | trixdb_storage::memory_tree::Tree::scan (trixdb-storage\src\memory_tree.rs:236:0) | trixdb_storage::kv::impl$3::visit (trixdb-storage\src\kv.rs:329:0) |
| 8,800 | 1.8% | 103 | trixdb_core::types::impl$36::fmt (trixdb-core\src\types.rs:320:0) | query_patterns::run_pattern::closure$1 (src\bin\query_patterns.rs:675:0) |
| 2,420 | 0.5% | 151 | trixdb_executor::volcano::runtime::RowBuf::with_capacity (src\volcano\runtime.rs:110:0) | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::LimitExec> |
| 1,768 | 0.4% | 122 | trixdb_sql::frontend_compiler::compiled::open_node (src\frontend_compiler\compiled.rs:599:0) | trixdb_sql::frontend_compiler::compiled::open_clauses (src\frontend_compiler\compiled.rs:336:0) |
| 1,540 | 0.3% | 5,239 | trixdb_executor::scan::impl$2::refill_rows::closure$0 (trixdb-executor\src\scan.rs:1666:0) | trixdb_storage::kv::impl$3::visit (trixdb-storage\src\kv.rs:330:0) |
| 1,540 | 0.3% | 2,619 | trixdb_executor::scan::LazyScan::refill_rows (trixdb-executor\src\scan.rs:1687:0) | trixdb_executor::scan::LazyScan::next_row_into (trixdb-executor\src\scan.rs:1320:0) |
| 1,540 | 0.3% | 25 | trixdb_core::types::impl$41::clone (trixdb-core\src\types.rs:452:0) | trixdb_executor::operators::sort::SortExec::new (src\operators\sort.rs:515:0) |
| 1,326 | 0.3% | 76 | trixdb_sql::frontend_compiler::compiled::open_scan (src\frontend_compiler\compiled.rs:1039:0) | trixdb_sql::frontend_compiler::compiled::open_node (src\frontend_compiler\compiled.rs:431:0) |
| 1,320 | 0.3% | 8 | trixdb_catalog::catalog::CatalogState::table (trixdb-catalog\src\catalog.rs:1520:0) | trixdb_engine::prepared::object_version_matches (trixdb-engine\src\prepared.rs:233:0) |
| 1,320 | 0.3% | 688 | trixdb_executor::operators::sort::SortExec::initialize (src\operators\sort.rs:646:0) | trixdb_executor::operators::sort::impl$7::next_into (src\operators\sort.rs:786:0) |

## mysql-upsert_commit

Total 29,076 allocations, 2,235 KiB (132 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 880 | 3.0% | 6 | trixdb_catalog::catalog::CatalogState::table (trixdb-catalog\src\catalog.rs:1520:0) | trixdb_engine::prepared::object_version_matches (trixdb-engine\src\prepared.rs:233:0) |
| 880 | 3.0% | 87 | query_patterns::patterns::closure$24 (src\bin\query_patterns.rs:352:0) | query_patterns::run_pattern::closure$0 (src\bin\query_patterns.rs:633:0) |
| 660 | 2.3% | 43 | trixdb_engine::upsert::apply (trixdb-engine\src\upsert.rs:43:0) | trixdb_engine::dml::insert_tracked (trixdb-engine\src\dml.rs:1296:0) |
| 660 | 2.3% | 15 | trixdb_core::cancel::Cancel::new (trixdb-core\src\cancel.rs:73:0) | trixdb_engine::session::SessionCore::open_statement_cancel (trixdb-engine\src\session.rs:328:0) |
| 660 | 2.3% | 208 | trixdb_engine::execution::StatementEnv::dispatch (trixdb-engine\src\execution.rs:194:0) | trixdb_engine::session::Session::run_compiled (trixdb-engine\src\execution.rs:1373:0) |
| 444 | 1.5% | 26 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:844:0) | trixdb_ir::expr::arena::BoundExpr::literal (src\expr\arena.rs:972:0) |
| 441 | 1.5% | 21 | trixdb_ir::mysql::Env::new (src\mysql\mod.rs:788:0) | trixdb_engine::config::LanguageState::mysql_env (trixdb-engine\src\config.rs:383:0) |
| 441 | 1.5% | 76 | trixdb_engine::config::LanguageState::mysql_env (trixdb-engine\src\config.rs:390:0) | trixdb_engine::config::LanguageState::capture_runtime_frame (trixdb-engine\src\config.rs:436:0) |
| 441 | 1.5% | 3 | enum2$<core::option::Option<ref$<str$> > >::map_or_else (core\src\option.rs:1276:0) | trixdb_engine::config::LanguageState::capture_runtime_frame (trixdb-engine\src\config.rs:414:0) |
| 440 | 1.5% | 36 | trixdb_storage::txn::LockTable::acquire_impl (trixdb-storage\src\txn.rs:560:0) | trixdb_storage::txn::LockTable::acquire (trixdb-storage\src\txn.rs:457:0) |
| 440 | 1.5% | 6 | trixdb_storage::txn::CoordinatorState::process_batch_with_txns (trixdb-storage\src\txn.rs:1055:0) | trixdb_storage::txn::Transaction::submit_commit (trixdb-storage\src\txn.rs:2753:0) |
| 440 | 1.5% | 31 | trixdb_storage::txn::CoordinatorState::process_batch_with_txns (trixdb-storage\src\txn.rs:1163:0) | trixdb_storage::txn::Transaction::submit_commit (trixdb-storage\src\txn.rs:2753:0) |
| 440 | 1.5% | 160 | trixdb_storage::txn::Transaction::submit_commit (trixdb-storage\src\txn.rs:2740:0) | trixdb_engine::session::SessionCore::commit_outcome (trixdb-engine\src\session.rs:973:0) |
| 440 | 1.5% | 3 | trixdb_engine::triggers::impl$5::new::closure$1 (trixdb-engine\src\triggers.rs:697:0) | enum2$<core::option::Option<ref$<trixdb_ir::ObjectVersion> > >::map (core\src\option.rs:1163:0) |
| 440 | 1.5% | 7 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::validate_handle_generation (trixdb-engine\src\prepared.rs:765:0) |

## oracle-group_by_status

Total 23,630,775 allocations, 830,025 KiB (107,413 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 5,900,000 | 25.0% | 737,500 | trixdb_executor::volcano::agg::impl$0::initialize::closure$5<trixdb_ir::expr::arena::BoundExpr> (src\volcano\agg.rs:446: | trixdb_executor::operators::filter::impl$11::drain::closure$0 (src\operators\filter.rs:456:0) |
| 5,900,000 | 25.0% | 29,928 | trixdb_ir::expr::arena::ExprRef::eval_ctx (src\expr\eval.rs:74:0) | trixdb_ir::expr::arena::ExprRef::eval (src\expr\eval.rs:55:0) |
| 5,900,000 | 25.0% | 29,928 | enum2$<trixdb_executor::volcano::runtime::KeyDomain>::coerce (src\volcano\runtime.rs:365:0) | trixdb_executor::volcano::runtime::coerce_key_row::closure$0 (src\volcano\runtime.rs:383:0) |
| 5,900,000 | 25.0% | 29,928 | trixdb_storage::key_codec::PostcardValueCursor::value (trixdb-storage\src\key_codec.rs:1328:0) | trixdb_storage::key_codec::decode_v2_column (trixdb-storage\src\key_codec.rs:812:0) |
| 5,074 | 0.0% | 66 | trixdb_core::types::impl$36::fmt (trixdb-core\src\types.rs:320:0) | query_patterns::run_pattern::closure$1 (src\bin\query_patterns.rs:675:0) |
| 1,309 | 0.0% | 94 | trixdb_sql::frontend_compiler::compiled::open_node::closure$9 (src\frontend_compiler\compiled.rs:573:0) | trixdb_sql::frontend_compiler::compiled::Opened::wrap<trixdb_sql::frontend_compiler::compiled::open_ |
| 1,180 | 0.0% | 258 | trixdb_executor::volcano::agg::HashAggregateExec<trixdb_ir::expr::arena::BoundExpr>::initialize<trixdb_ir::expr::arena:: | trixdb_executor::volcano::agg::impl$2::next_into<trixdb_ir::expr::arena::BoundExpr> (src\volcano\agg |
| 1,180 | 0.0% | 19 | trixdb_core::types::impl$41::clone (trixdb-core\src\types.rs:452:0) | trixdb_executor::operators::sort::SortExec::new (src\operators\sort.rs:515:0) |
| 962 | 0.0% | 56 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:844:0) | trixdb_ir::expr::arena::BoundExpr::column (src\expr\arena.rs:1006:0) |
| 826 | 0.0% | 68 | trixdb_executor::volcano::agg::impl$0::initialize::closure$5<trixdb_ir::expr::arena::BoundExpr> (src\volcano\agg.rs:466: | trixdb_executor::operators::filter::impl$11::drain::closure$0 (src\operators\filter.rs:456:0) |
| 714 | 0.0% | 41 | trixdb_sql::frontend_compiler::compiled::open_scan (src\frontend_compiler\compiled.rs:1039:0) | trixdb_sql::frontend_compiler::compiled::open_node (src\frontend_compiler\compiled.rs:431:0) |
| 708 | 0.0% | 88 | trixdb_executor::volcano::runtime::RowBuf::with_capacity (src\volcano\runtime.rs:110:0) | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExe |
| 595 | 0.0% | 34 | trixdb_sql::frontend_compiler::compiled::open_clauses (src\frontend_compiler\compiled.rs:339:0) | trixdb_sql::frontend_compiler::compiled::open_query (src\frontend_compiler\compiled.rs:279:0) |
| 595 | 0.0% | 4 | trixdb_core::types::impl$41::clone (trixdb-core\src\types.rs:452:0) | trixdb_sql::frontend_compiler::compiled::open_selection (src\frontend_compiler\compiled.rs:1158:0) |
| 595 | 0.0% | 34 | trixdb_sql::frontend_compiler::compiled::open_clauses (src\frontend_compiler\compiled.rs:382:0) | trixdb_sql::frontend_compiler::compiled::open_query (src\frontend_compiler\compiled.rs:279:0) |

## oracle-in_list_10

Total 65,009 allocations, 6,168 KiB (295 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 8,800 | 13.5% | 103 | trixdb_core::types::impl$36::fmt (trixdb-core\src\types.rs:320:0) | query_patterns::run_pattern::closure$1 (src\bin\query_patterns.rs:675:0) |
| 5,525 | 8.5% | 768 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:844:0) | trixdb_ir::expr::arena::BoundExpr::assemble (src\expr\arena.rs:813:0) |
| 5,525 | 8.5% | 768 | trixdb_ir::expr::arena::ExprRef::to_expr (src\expr\arena.rs:578:0) | trixdb_dialect_oracle::typing::complete_tree<trixdb_dialect_oracle::typing::RuntimeHost> (trixdb-dia |
| 4,862 | 7.5% | 285 | trixdb_ir::expr::arena::ExprRef::to_expr (src\expr\arena.rs:578:0) | trixdb_dialect_oracle::typing::complete_tree::closure$0 (trixdb-dialect-oracle\src\typing.rs:501:0) |
| 4,420 | 6.8% | 259 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:844:0) | trixdb_ir::expr::arena::BoundExpr::literal (src\expr\arena.rs:972:0) |
| 4,400 | 6.8% | 825 | trixdb_storage::key_codec::decode_row_v2_complement_into (trixdb-storage\src\key_codec.rs:891:0) | trixdb_executor::scan::decode_accepted (trixdb-executor\src\scan.rs:965:0) |
| 2,420 | 3.7% | 151 | trixdb_executor::volcano::runtime::RowBuf::with_capacity (src\volcano\runtime.rs:110:0) | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExe |
| 1,105 | 1.7% | 59 | trixdb_sql::frontend_compiler::compiled::open_scan (src\frontend_compiler\compiled.rs:1039:0) | trixdb_sql::frontend_compiler::compiled::open_node (src\frontend_compiler\compiled.rs:431:0) |
| 892 | 1.4% | 51 | trixdb_ir::expr::arena::BoundExpr::assemble (src\expr\arena.rs:817:0) | trixdb_ir::expr::arena::BoundExpr::in_list<trixdb_ir::expr::arena::BoundExpr> (src\expr\arena.rs:109 |
| 884 | 1.4% | 50 | trixdb_ir::expr::arena::BoundExpr::assemble (src\expr\arena.rs:817:0) | trixdb_ir::expr::arena::ExprRef::try_rebuild<trixdb_dialect_oracle::typing::complete_tree::closure_e |
| 884 | 1.4% | 4 | trixdb_core::types::impl$41::clone (trixdb-core\src\types.rs:452:0) | trixdb_sql::frontend_compiler::compiled::open_selection (src\frontend_compiler\compiled.rs:1132:0) |
| 884 | 1.4% | 4 | trixdb_core::types::impl$41::clone (trixdb-core\src\types.rs:452:0) | trixdb_sql::frontend_compiler::compiled::open_selection (src\frontend_compiler\compiled.rs:1158:0) |
| 880 | 1.4% | 4 | trixdb_core::types::impl$41::clone (trixdb-core\src\types.rs:452:0) | trixdb_executor::operators::filter::RownumExec::new (src\operators\filter.rs:400:0) |
| 880 | 1.4% | 7 | trixdb_catalog::catalog::CatalogState::table (trixdb-catalog\src\catalog.rs:1520:0) | trixdb_engine::prepared::object_version_matches (trixdb-engine\src\prepared.rs:233:0) |
| 663 | 1.0% | 30 | trixdb_sql::frontend_compiler::compiled::open_node (src\frontend_compiler\compiled.rs:599:0) | trixdb_sql::frontend_compiler::compiled::open_clauses (src\frontend_compiler\compiled.rs:336:0) |

## oracle-insert_100_commit

Total 2,396,241 allocations, 159,186 KiB (10,892 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 176,000 | 7.3% | 10,312 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:844:0) | trixdb_ir::expr::arena::BoundExpr::literal (src\expr\arena.rs:972:0) |
| 88,000 | 3.7% | 559 | trixdb_catalog::catalog::CatalogState::table (trixdb-catalog\src\catalog.rs:1520:0) | trixdb_engine::prepared::object_version_matches (trixdb-engine\src\prepared.rs:233:0) |
| 88,000 | 3.7% | 1,837 | trixdb_storage::txn::CoordinatorState::process_batch_with_txns (trixdb-storage\src\txn.rs:1055:0) | trixdb_storage::txn::Transaction::submit_commit (trixdb-storage\src\txn.rs:2753:0) |
| 88,000 | 3.7% | 34,375 | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > (src\expr\arena.rs:893:0) | trixdb_compiler_port::frame::Frame::expr (trixdb-compiler-port\src\frame.rs:89:0) |
| 88,000 | 3.7% | 3,427 | trixdb_storage::kv::impl$4::apply_batch (trixdb-storage\src\kv.rs:402:0) | trixdb_storage::txn::CoordinatorState::process_batch_with_txns (trixdb-storage\src\txn.rs:1113:0) |
| 88,000 | 3.7% | 1,031 | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > (src\expr\arena.rs:896:0) | trixdb_compiler_port::frame::Frame::expr (trixdb-compiler-port\src\frame.rs:89:0) |
| 88,000 | 3.7% | 3,438 | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > (src\expr\arena.rs:935:0) | trixdb_compiler_port::frame::Frame::expr (trixdb-compiler-port\src\frame.rs:89:0) |
| 66,000 | 2.8% | 4,340 | query_patterns::patterns::closure$20::closure$0 (src\bin\query_patterns.rs:297:0) | query_patterns::patterns::closure$20 (src\bin\query_patterns.rs:300:0) |
| 65,560 | 2.7% | 6,641 | trixdb_engine::session::Session::run_compiled (trixdb-engine\src\execution.rs:1373:0) | trixdb_engine::session::Session::run_admitted (trixdb-engine\src\execution.rs:1149:0) |
| 45,540 | 1.9% | 4,411 | trixdb_storage::txn::CoordinatorState::process_batch_with_txns (trixdb-storage\src\txn.rs:1163:0) | trixdb_storage::txn::Transaction::submit_commit (trixdb-storage\src\txn.rs:2753:0) |
| 44,220 | 1.8% | 920 | trixdb_storage::txn::LockTable::acquire_impl (trixdb-storage\src\txn.rs:558:0) | trixdb_storage::txn::LockTable::acquire (trixdb-storage\src\txn.rs:457:0) |
| 44,220 | 1.8% | 3,627 | trixdb_storage::txn::LockTable::acquire_impl (trixdb-storage\src\txn.rs:560:0) | trixdb_storage::txn::LockTable::acquire (trixdb-storage\src\txn.rs:457:0) |
| 44,001 | 1.8% | 344 | enum2$<core::option::Option<ref$<str$> > >::map_or_else (core\src\option.rs:1276:0) | trixdb_engine::config::LanguageState::capture_runtime_frame (trixdb-engine\src\config.rs:414:0) |
| 44,000 | 1.8% | 666 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::validate_handle_generation (trixdb-engine\src\prepared.rs:765:0) |
| 44,000 | 1.8% | 666 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::authorize (trixdb-engine\src\execution.rs:988:0) |

## oracle-insert_commit

Total 72,529 allocations, 5,228 KiB (330 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 4,400 | 6.1% | 258 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:844:0) | trixdb_ir::expr::arena::BoundExpr::literal (src\expr\arena.rs:972:0) |
| 2,642 | 3.6% | 17 | trixdb_catalog::catalog::CatalogState::table (trixdb-catalog\src\catalog.rs:1520:0) | trixdb_engine::prepared::object_version_matches (trixdb-engine\src\prepared.rs:233:0) |
| 2,200 | 3.0% | 31 | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > (src\expr\arena.rs:896:0) | trixdb_compiler_port::frame::Frame::expr (trixdb-compiler-port\src\frame.rs:89:0) |
| 2,200 | 3.0% | 154 | trixdb_storage::txn::CoordinatorState::process_batch_with_txns (trixdb-storage\src\txn.rs:1055:0) | trixdb_storage::txn::Transaction::submit_commit (trixdb-storage\src\txn.rs:2753:0) |
| 2,200 | 3.0% | 894 | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > (src\expr\arena.rs:893:0) | trixdb_compiler_port::frame::Frame::expr (trixdb-compiler-port\src\frame.rs:89:0) |
| 2,200 | 3.0% | 86 | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > (src\expr\arena.rs:935:0) | trixdb_compiler_port::frame::Frame::expr (trixdb-compiler-port\src\frame.rs:89:0) |
| 1,760 | 2.4% | 65 | trixdb_storage::kv::impl$4::apply_batch (trixdb-storage\src\kv.rs:402:0) | trixdb_storage::txn::CoordinatorState::process_batch_with_txns (trixdb-storage\src\txn.rs:1113:0) |
| 1,320 | 1.8% | 19 | trixdb_storage::txn::LockTable::acquire_impl (trixdb-storage\src\txn.rs:558:0) | trixdb_storage::txn::LockTable::acquire (trixdb-storage\src\txn.rs:457:0) |
| 1,320 | 1.8% | 72 | trixdb_storage::txn::CoordinatorState::process_batch_with_txns (trixdb-storage\src\txn.rs:1163:0) | trixdb_storage::txn::Transaction::submit_commit (trixdb-storage\src\txn.rs:2753:0) |
| 1,320 | 1.8% | 108 | trixdb_storage::txn::LockTable::acquire_impl (trixdb-storage\src\txn.rs:560:0) | trixdb_storage::txn::LockTable::acquire (trixdb-storage\src\txn.rs:457:0) |
| 1,320 | 1.8% | 20 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::validate_handle_generation (trixdb-engine\src\prepared.rs:765:0) |
| 1,320 | 1.8% | 20 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::authorize (trixdb-engine\src\execution.rs:988:0) |
| 1,320 | 1.8% | 20 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::validate_handle_identity (trixdb-engine\src\prepared.rs:746:0) |
| 1,101 | 1.5% | 9 | enum2$<core::option::Option<ref$<str$> > >::map_or_else (core\src\option.rs:1276:0) | trixdb_engine::config::LanguageState::capture_runtime_frame (trixdb-engine\src\config.rs:414:0) |
| 1,100 | 1.5% | 26 | trixdb_core::cancel::Cancel::new (trixdb-core\src\cancel.rs:73:0) | trixdb_engine::session::SessionCore::open_statement_cancel (trixdb-engine\src\session.rs:328:0) |

## oracle-join_group_region

Total 39,396,398 allocations, 2,242,747 KiB (179,075 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 4,882,080 | 12.4% | 239,922 | trixdb_executor::scan::impl$2::refill_index_probe::closure$2 (trixdb-executor\src\scan.rs:1883:0) | trixdb_storage::kv::impl$3::visit (trixdb-storage\src\kv.rs:330:0) |
| 4,200,000 | 10.7% | 36,327 | trixdb_storage::key_codec::row_prefix (trixdb-storage\src\key_codec.rs:188:0) | trixdb_rowstore::keyutil::row_key_for_pk_suffix (trixdb-rowstore\src\keyutil.rs:188:0) |
| 4,200,000 | 10.7% | 131,250 | trixdb_executor::volcano::join::IndexedNestedLoopExec<trixdb_ir::expr::arena::BoundExpr>::key_matches_in<trixdb_ir::expr | trixdb_executor::volcano::join::impl$5::next_into::closure$2 (src\volcano\join.rs:570:0) |
| 4,200,000 | 10.7% | 525,000 | trixdb_executor::volcano::join::IndexedNestedLoopExec<trixdb_ir::expr::arena::BoundExpr>::key_matches_in<trixdb_ir::expr | trixdb_executor::volcano::join::impl$5::next_into::closure$2 (src\volcano\join.rs:570:0) |
| 2,112,306 | 5.4% | 329,663 | trixdb_storage::key_codec::decode_row_projected_into (trixdb-storage\src\key_codec.rs:1023:0) | trixdb_rowstore::encode::decode_scanned_row_into (trixdb-rowstore\src\encode.rs:38:0) |
| 2,100,000 | 5.3% | 10,259 | enum2$<trixdb_executor::volcano::runtime::KeyDomain>::coerce (src\volcano\runtime.rs:365:0) | trixdb_executor::volcano::runtime::coerce_key_row::closure$0 (src\volcano\runtime.rs:383:0) |
| 2,100,000 | 5.3% | 15,819 | trixdb_rowstore::keyutil::index_key_pk_suffix::closure$0 (trixdb-rowstore\src\keyutil.rs:182:0) | enum2$<core::result::Result<ref$<slice2$<u8> >,enum2$<trixdb_core::error::DbError> > >::map (core\sr |
| 2,100,000 | 5.3% | 10,259 | trixdb_core::types::impl$37::clone (trixdb-core\src\types.rs:327:0) | trixdb_executor::volcano::join::impl$5::next_into<trixdb_ir::expr::arena::BoundExpr> (src\volcano\jo |
| 2,100,000 | 5.3% | 10,259 | trixdb_ir::expr::arena::ExprRef::eval_ctx (src\expr\eval.rs:74:0) | trixdb_ir::expr::arena::ExprRef::eval (src\expr\eval.rs:55:0) |
| 2,100,000 | 5.3% | 262,500 | trixdb_executor::volcano::agg::impl$0::initialize::closure$5<trixdb_ir::expr::arena::BoundExpr> (src\volcano\agg.rs:446: | trixdb_executor::operators::filter::impl$11::drain::closure$0 (src\operators\filter.rs:456:0) |
| 2,100,000 | 5.3% | 26,073 | trixdb_executor::scan::LazyScan::buffer_row_slice (trixdb-executor\src\scan.rs:1614:0) | trixdb_executor::scan::impl$2::refill_index_probe::closure$1::closure$0 (trixdb-executor\src\scan.rs |
| 840,042 | 2.1% | 11,076 | trixdb_executor::inl::impl$2::open (trixdb-executor\src\inl.rs:207:0) | trixdb_executor::volcano::join::impl$5::next_into::closure$0 (src\volcano\join.rs:553:0) |
| 431,592 | 1.1% | 61,871 | trixdb_executor::volcano::join::IndexedNestedLoopExec<trixdb_ir::expr::arena::BoundExpr>::refill_chunk<trixdb_ir::expr:: | trixdb_executor::volcano::join::impl$5::next_into<trixdb_ir::expr::arena::BoundExpr> (src\volcano\jo |
| 431,592 | 1.1% | 32,655 | trixdb_executor::volcano::join::IndexedNestedLoopExec<trixdb_ir::expr::arena::BoundExpr>::refill_chunk<trixdb_ir::expr:: | trixdb_executor::volcano::join::impl$5::next_into<trixdb_ir::expr::arena::BoundExpr> (src\volcano\jo |
| 421,722 | 1.1% | 6,559 | trixdb_storage::memory_tree::Tree::scan (trixdb-storage\src\memory_tree.rs:236:0) | trixdb_storage::kv::impl$3::visit (trixdb-storage\src\kv.rs:329:0) |

## oracle-left_join_3

Total 26,303,364 allocations, 3,871,920 KiB (119,561 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 8,700,000 | 33.1% | 1,087,500 | trixdb_executor::volcano::join::HashJoinExec<trixdb_ir::expr::arena::BoundExpr>::initialize_right<trixdb_ir::expr::arena | trixdb_executor::volcano::join::impl$14::next_into<trixdb_ir::expr::arena::BoundExpr> (src\volcano\j |
| 8,700,000 | 33.1% | 271,875 | trixdb_executor::volcano::join::HashJoinExec<trixdb_ir::expr::arena::BoundExpr>::initialize_right<trixdb_ir::expr::arena | trixdb_executor::volcano::join::impl$14::next_into<trixdb_ir::expr::arena::BoundExpr> (src\volcano\j |
| 8,699,884 | 33.1% | 1,178,109 | trixdb_storage::key_codec::decode_row_projected_into (trixdb-storage\src\key_codec.rs:1023:0) | trixdb_rowstore::encode::decode_scanned_row_into (trixdb-rowstore\src\encode.rs:38:0) |
| 68,324 | 0.3% | 1,662 | trixdb_executor::scan::LazyScan::refill_rows (trixdb-executor\src\scan.rs:1689:0) | trixdb_executor::scan::LazyScan::next_row_into (trixdb-executor\src\scan.rs:1320:0) |
| 34,336 | 0.1% | 168 | trixdb_executor::scan::LazyScan::refill_rows (trixdb-executor\src\scan.rs:1640:0) | trixdb_executor::scan::LazyScan::next_row_into (trixdb-executor\src\scan.rs:1320:0) |
| 34,336 | 0.1% | 2,146 | trixdb_storage::memory_tree::Tree::scan (trixdb-storage\src\memory_tree.rs:227:0) | trixdb_storage::kv::impl$3::visit (trixdb-storage\src\kv.rs:329:0) |
| 34,336 | 0.1% | 168 | trixdb_storage::memory_tree::Tree::scan (trixdb-storage\src\memory_tree.rs:236:0) | trixdb_storage::kv::impl$3::visit (trixdb-storage\src\kv.rs:329:0) |
| 3,732 | 0.0% | 39 | trixdb_core::types::impl$36::fmt (trixdb-core\src\types.rs:320:0) | query_patterns::run_pattern::closure$1 (src\bin\query_patterns.rs:675:0) |
| 1,798 | 0.0% | 534,517 | trixdb_executor::volcano::join::HashJoinExec<trixdb_ir::expr::arena::BoundExpr>::initialize_right<trixdb_ir::expr::arena | trixdb_executor::volcano::join::impl$14::next_into<trixdb_ir::expr::arena::BoundExpr> (src\volcano\j |
| 1,798 | 0.0% | 89,086 | trixdb_executor::volcano::join::HashJoinExec<trixdb_ir::expr::arena::BoundExpr>::initialize_right<trixdb_ir::expr::arena | trixdb_executor::volcano::join::impl$14::next_into<trixdb_ir::expr::arena::BoundExpr> (src\volcano\j |
| 1,798 | 0.0% | 534,517 | trixdb_executor::volcano::join::HashJoinExec<trixdb_ir::expr::arena::BoundExpr>::initialize_right<trixdb_ir::expr::arena | trixdb_executor::volcano::join::impl$14::next_into<trixdb_ir::expr::arena::BoundExpr> (src\volcano\j |
| 1,624 | 0.0% | 157,778 | trixdb_executor::volcano::join::HashJoinExec<trixdb_ir::expr::arena::BoundExpr>::initialize_right<trixdb_ir::expr::arena | trixdb_executor::volcano::join::impl$14::next_into<trixdb_ir::expr::arena::BoundExpr> (src\volcano\j |
| 1,416 | 0.0% | 88 | trixdb_sql::frontend_compiler::compiled::open_general (src\frontend_compiler\compiled.rs:1337:0) | trixdb_sql::frontend_compiler::compiled::open_join (src\frontend_compiler\compiled.rs:1303:0) |
| 1,276 | 0.0% | 7 | trixdb_core::types::impl$41::clone (trixdb-core\src\types.rs:452:0) | trixdb_executor::volcano::join::HashJoinExec<trixdb_ir::expr::arena::BoundExpr>::new<trixdb_ir::expr |
| 944 | 0.0% | 52 | trixdb_sql::frontend_compiler::compiled::open_scan (src\frontend_compiler\compiled.rs:1039:0) | trixdb_sql::frontend_compiler::compiled::open_node (src\frontend_compiler\compiled.rs:431:0) |

## oracle-lob_read_100k

Total 18,698 allocations, 89,114 KiB (85 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 1,112 | 5.9% | 122 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:844:0) | trixdb_ir::expr::arena::BoundExpr::assemble (src\expr\arena.rs:813:0) |
| 1,110 | 5.9% | 121 | trixdb_ir::expr::arena::ExprRef::to_expr (src\expr\arena.rs:578:0) | trixdb_dialect_oracle::typing::complete_tree<trixdb_dialect_oracle::typing::RuntimeHost> (trixdb-dia |
| 888 | 4.7% | 52 | trixdb_ir::expr::arena::ExprRef::to_expr (src\expr\arena.rs:578:0) | trixdb_dialect_oracle::typing::complete_tree::closure$0 (trixdb-dialect-oracle\src\typing.rs:501:0) |
| 880 | 4.7% | 5 | trixdb_catalog::catalog::CatalogState::table (trixdb-catalog\src\catalog.rs:1520:0) | trixdb_engine::prepared::object_version_matches (trixdb-engine\src\prepared.rs:233:0) |
| 880 | 4.7% | 66,011 | trixdb_core::types::impl$36::fmt (trixdb-core\src\types.rs:320:0) | query_patterns::run_pattern::closure$1 (src\bin\query_patterns.rs:675:0) |
| 665 | 3.6% | 95 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:844:0) | trixdb_ir::expr::arena::BoundExpr::column (src\expr\arena.rs:1006:0) |
| 660 | 3.5% | 24 | query_patterns::patterns::closure$18 (src\bin\query_patterns.rs:278:0) | query_patterns::run_pattern::closure$0 (src\bin\query_patterns.rs:633:0) |
| 446 | 2.4% | 26 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:844:0) | trixdb_ir::expr::arena::BoundExpr::literal (src\expr\arena.rs:972:0) |
| 444 | 2.4% | 9 | trixdb_ir::expr::arena::BoundExpr::assemble<array$<trixdb_ir::expr::arena::BoundExpr,2> > (src\expr\arena.rs:817:0) | trixdb_dialect_oracle::typing::complete_tree<trixdb_dialect_oracle::typing::RuntimeHost> (trixdb-dia |
| 444 | 2.4% | 9 | trixdb_ir::expr::arena::BoundExpr::assemble (src\expr\arena.rs:817:0) | trixdb_ir::expr::arena::ExprRef::try_rebuild<trixdb_dialect_oracle::typing::complete_tree::closure_e |
| 440 | 2.4% | 15 | trixdb_sql::frontend_compiler::direct::try_execute_direct_point (src\frontend_compiler\direct.rs:1594:0) | trixdb_sql::frontend_compiler::direct::execute_txn (src\frontend_compiler\direct.rs:1406:0) |
| 440 | 2.4% | 7 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::validate_handle_generation (trixdb-engine\src\prepared.rs:765:0) |
| 440 | 2.4% | 7 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::authorize (trixdb-engine\src\execution.rs:988:0) |
| 440 | 2.4% | 15 | trixdb_sql::frontend_compiler::direct::impl$7::clone (src\frontend_compiler\direct.rs:55:0) | trixdb_sql::frontend_compiler::direct::oracle_prepared_plan (src\frontend_compiler\direct.rs:537:0) |
| 440 | 2.4% | 7 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::validate_handle_identity (trixdb-engine\src\prepared.rs:746:0) |

## oracle-pk_point

Total 21,507 allocations, 1,289 KiB (98 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 2,003 | 9.3% | 28 | trixdb_core::types::impl$36::fmt (trixdb-core\src\types.rs:320:0) | query_patterns::run_pattern::closure$1 (src\bin\query_patterns.rs:675:0) |
| 1,112 | 5.2% | 122 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:844:0) | trixdb_ir::expr::arena::BoundExpr::assemble (src\expr\arena.rs:813:0) |
| 1,110 | 5.2% | 121 | trixdb_ir::expr::arena::ExprRef::to_expr (src\expr\arena.rs:578:0) | trixdb_dialect_oracle::typing::complete_tree<trixdb_dialect_oracle::typing::RuntimeHost> (trixdb-dia |
| 1,100 | 5.1% | 59 | trixdb_sql::frontend_compiler::direct::try_execute_direct_point (src\frontend_compiler\direct.rs:1594:0) | trixdb_sql::frontend_compiler::direct::execute_txn (src\frontend_compiler\direct.rs:1406:0) |
| 1,100 | 5.1% | 59 | trixdb_sql::frontend_compiler::direct::impl$7::clone (src\frontend_compiler\direct.rs:55:0) | trixdb_sql::frontend_compiler::direct::oracle_prepared_plan (src\frontend_compiler\direct.rs:537:0) |
| 888 | 4.1% | 52 | trixdb_ir::expr::arena::ExprRef::to_expr (src\expr\arena.rs:578:0) | trixdb_dialect_oracle::typing::complete_tree::closure$0 (trixdb-dialect-oracle\src\typing.rs:501:0) |
| 880 | 4.1% | 7 | trixdb_catalog::catalog::CatalogState::table (trixdb-catalog\src\catalog.rs:1520:0) | trixdb_engine::prepared::object_version_matches (trixdb-engine\src\prepared.rs:233:0) |
| 671 | 3.1% | 95 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:844:0) | trixdb_ir::expr::arena::BoundExpr::column (src\expr\arena.rs:1006:0) |
| 446 | 2.1% | 26 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:844:0) | trixdb_ir::expr::arena::BoundExpr::literal (src\expr\arena.rs:972:0) |
| 444 | 2.1% | 9 | trixdb_ir::expr::arena::BoundExpr::assemble<array$<trixdb_ir::expr::arena::BoundExpr,2> > (src\expr\arena.rs:817:0) | trixdb_dialect_oracle::typing::complete_tree<trixdb_dialect_oracle::typing::RuntimeHost> (trixdb-dia |
| 444 | 2.1% | 9 | trixdb_ir::expr::arena::BoundExpr::assemble (src\expr\arena.rs:817:0) | trixdb_ir::expr::arena::ExprRef::try_rebuild<trixdb_dialect_oracle::typing::complete_tree::closure_e |
| 440 | 2.0% | 4 | trixdb_storage::key_codec::PostcardValueCursor::value (trixdb-storage\src\key_codec.rs:1328:0) | trixdb_storage::key_codec::decode_v2_column (trixdb-storage\src\key_codec.rs:812:0) |
| 440 | 2.0% | 7 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::validate_handle_generation (trixdb-engine\src\prepared.rs:765:0) |
| 440 | 2.0% | 20 | query_patterns::patterns::closure$0 (src\bin\query_patterns.rs:135:0) | query_patterns::run_pattern::closure$0 (src\bin\query_patterns.rs:633:0) |
| 440 | 2.0% | 7 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::authorize (trixdb-engine\src\execution.rs:988:0) |

## oracle-pk_range_100

Total 224,207 allocations, 15,656 KiB (1,019 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 131,962 | 58.9% | 1,546 | trixdb_core::types::impl$36::fmt (trixdb-core\src\types.rs:320:0) | query_patterns::run_pattern::closure$1 (src\bin\query_patterns.rs:675:0) |
| 28,160 | 12.6% | 6,600 | trixdb_storage::key_codec::decode_row_projected_into (trixdb-storage\src\key_codec.rs:1023:0) | trixdb_rowstore::encode::decode_scanned_row_into (trixdb-rowstore\src\encode.rs:38:0) |
| 22,220 | 9.9% | 2,083 | trixdb_executor::volcano::runtime::RowBuf::with_capacity (src\volcano\runtime.rs:110:0) | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::ProjectExe |
| 2,436 | 1.1% | 199 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:844:0) | trixdb_ir::expr::arena::BoundExpr::assemble (src\expr\arena.rs:813:0) |
| 2,210 | 1.0% | 157 | trixdb_sql::frontend_compiler::compiled::open_node (src\frontend_compiler\compiled.rs:599:0) | trixdb_sql::frontend_compiler::compiled::open_clauses (src\frontend_compiler\compiled.rs:336:0) |
| 1,770 | 0.8% | 104 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:844:0) | trixdb_ir::expr::arena::BoundExpr::literal (src\expr\arena.rs:972:0) |
| 1,554 | 0.7% | 147 | trixdb_ir::expr::arena::ExprRef::to_expr (src\expr\arena.rs:578:0) | trixdb_dialect_oracle::typing::complete_tree<trixdb_dialect_oracle::typing::RuntimeHost> (trixdb-dia |
| 1,337 | 0.6% | 79 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:844:0) | trixdb_ir::expr::arena::BoundExpr::column (src\expr\arena.rs:1006:0) |
| 1,332 | 0.6% | 78 | trixdb_ir::expr::arena::ExprRef::to_expr (src\expr\arena.rs:578:0) | trixdb_dialect_oracle::typing::complete_tree::closure$0 (trixdb-dialect-oracle\src\typing.rs:501:0) |
| 1,326 | 0.6% | 76 | trixdb_sql::frontend_compiler::compiled::open_scan (src\frontend_compiler\compiled.rs:1039:0) | trixdb_sql::frontend_compiler::compiled::open_node (src\frontend_compiler\compiled.rs:431:0) |
| 1,320 | 0.6% | 1,299 | trixdb_executor::scan::LazyScan::refill_rows (trixdb-executor\src\scan.rs:1687:0) | trixdb_executor::scan::LazyScan::next_row_into (trixdb-executor\src\scan.rs:1320:0) |
| 1,105 | 0.5% | 7 | trixdb_core::types::impl$41::clone (trixdb-core\src\types.rs:452:0) | trixdb_sql::frontend_compiler::compiled::open_selection (src\frontend_compiler\compiled.rs:1158:0) |
| 1,100 | 0.5% | 7 | trixdb_core::types::impl$41::clone (trixdb-core\src\types.rs:452:0) | trixdb_executor::operators::filter::RownumExec::new (src\operators\filter.rs:400:0) |
| 1,100 | 0.5% | 1,279 | trixdb_executor::scan::impl$2::refill_rows::closure$0 (trixdb-executor\src\scan.rs:1666:0) | trixdb_storage::kv::impl$3::visit (trixdb-storage\src\kv.rs:330:0) |
| 884 | 0.4% | 46 | trixdb_sql::frontend_compiler::compiled::open_clauses (src\frontend_compiler\compiled.rs:339:0) | trixdb_sql::frontend_compiler::compiled::open_query (src\frontend_compiler\compiled.rs:279:0) |

## oracle-scalar_subquery

Total 645,826 allocations, 51,353 KiB (2,936 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 61,600 | 9.5% | 3,128 | trixdb_sql::subquery_runner::impl$2::scalar (trixdb-sql\src\subquery_runner.rs:223:0) | trixdb_executor::operators::filter::impl$6::eval_slot (src\operators\filter.rs:307:0) |
| 43,726 | 6.8% | 378 | trixdb_storage::key_codec::row_prefix (trixdb-storage\src\key_codec.rs:188:0) | trixdb_rowstore::keyutil::row_key_for_pk_suffix (trixdb-rowstore\src\keyutil.rs:188:0) |
| 33,236 | 5.1% | 3,121 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:844:0) | trixdb_ir::expr::arena::BoundExpr::assemble (src\expr\arena.rs:813:0) |
| 27,505 | 4.3% | 1,572 | trixdb_sql::frontend_compiler::compiled::open_scan (src\frontend_compiler\compiled.rs:1039:0) | trixdb_sql::frontend_compiler::compiled::open_node (src\frontend_compiler\compiled.rs:431:0) |
| 23,554 | 3.6% | 2,554 | trixdb_ir::expr::arena::ExprRef::to_expr (src\expr\arena.rs:578:0) | trixdb_dialect_oracle::typing::complete_tree<trixdb_dialect_oracle::typing::RuntimeHost> (trixdb-dia |
| 22,884 | 3.5% | 142 | trixdb_core::types::impl$41::clone (trixdb-core\src\types.rs:452:0) | trixdb_sql::frontend_compiler::compiled::open_selection (src\frontend_compiler\compiled.rs:1158:0) |
| 22,880 | 3.5% | 142 | trixdb_core::types::impl$41::clone (trixdb-core\src\types.rs:452:0) | trixdb_executor::operators::filter::RownumExec::new (src\operators\filter.rs:400:0) |
| 22,000 | 3.4% | 339 | trixdb_executor::scan::LazyScan::scan_each (trixdb-executor\src\scan.rs:1441:0) | trixdb_executor::scan::impl$5::drain (trixdb-executor\src\scan.rs:2063:0) |
| 21,863 | 3.4% | 165 | trixdb_rowstore::keyutil::index_key_pk_suffix::closure$0 (trixdb-rowstore\src\keyutil.rs:182:0) | enum2$<core::result::Result<ref$<slice2$<u8> >,enum2$<trixdb_core::error::DbError> > >::map (core\sr |
| 19,370 | 3.0% | 1,135 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:844:0) | trixdb_ir::expr::arena::BoundExpr::literal (src\expr\arena.rs:972:0) |
| 18,932 | 2.9% | 1,109 | trixdb_ir::expr::arena::ExprRef::to_expr (src\expr\arena.rs:578:0) | trixdb_dialect_oracle::typing::complete_tree::closure$0 (trixdb-dialect-oracle\src\typing.rs:501:0) |
| 17,515 | 2.7% | 205 | trixdb_core::types::impl$36::fmt (trixdb-core\src\types.rs:320:0) | query_patterns::run_pattern::closure$1 (src\bin\query_patterns.rs:675:0) |
| 15,764 | 2.4% | 3,365 | trixdb_storage::key_codec::decode_row_projected_into (trixdb-storage\src\key_codec.rs:1023:0) | trixdb_rowstore::encode::decode_scanned_row_into (trixdb-rowstore\src\encode.rs:38:0) |
| 9,463 | 1.5% | 222 | trixdb_ir::expr::arena::BoundExpr::fill_slots<ref$<trixdb_compiler_port::frame::Frame> > (src\expr\arena.rs:896:0) | trixdb_compiler_port::frame::Frame::expr (trixdb-compiler-port\src\frame.rs:89:0) |
| 9,463 | 1.5% | 371 | trixdb_sql::frontend_compiler::compiled::open_clauses (src\frontend_compiler\compiled.rs:339:0) | trixdb_sql::frontend_compiler::compiled::open_query (src\frontend_compiler\compiled.rs:279:0) |

## oracle-secondary_eq

Total 33,088 allocations, 2,150 KiB (150 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 7,518 | 22.7% | 101 | trixdb_core::types::impl$36::fmt (trixdb-core\src\types.rs:320:0) | query_patterns::run_pattern::closure$1 (src\bin\query_patterns.rs:675:0) |
| 2,640 | 8.0% | 200 | trixdb_sql::frontend_compiler::direct::execute_txn (src\frontend_compiler\direct.rs:1419:0) | trixdb_sql::query::impl$1::open (trixdb-sql\src\query.rs:115:0) |
| 1,360 | 4.1% | 128 | trixdb_executor::volcano::runtime::RowBuf::with_capacity (src\volcano\runtime.rs:110:0) | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::index_range::IndexRangeExec<t |
| 1,140 | 3.4% | 6 | trixdb_storage::key_codec::PostcardValueCursor::value (trixdb-storage\src\key_codec.rs:1328:0) | trixdb_storage::key_codec::decode_v2_column (trixdb-storage\src\key_codec.rs:812:0) |
| 1,140 | 3.4% | 107 | trixdb_sql::frontend_compiler::direct::project_row_vals (src\frontend_compiler\direct.rs:1226:0) | trixdb_executor::index_range::impl$1::refill::closure$0<trixdb_sql::frontend_compiler::direct::Direc |
| 1,112 | 3.4% | 122 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:844:0) | trixdb_ir::expr::arena::BoundExpr::assemble (src\expr\arena.rs:813:0) |
| 1,110 | 3.4% | 121 | trixdb_ir::expr::arena::ExprRef::to_expr (src\expr\arena.rs:578:0) | trixdb_dialect_oracle::typing::complete_tree<trixdb_dialect_oracle::typing::RuntimeHost> (trixdb-dia |
| 888 | 2.7% | 52 | trixdb_ir::expr::arena::ExprRef::to_expr (src\expr\arena.rs:578:0) | trixdb_dialect_oracle::typing::complete_tree::closure$0 (trixdb-dialect-oracle\src\typing.rs:501:0) |
| 880 | 2.7% | 6 | trixdb_catalog::catalog::CatalogState::table (trixdb-catalog\src\catalog.rs:1520:0) | trixdb_engine::prepared::object_version_matches (trixdb-engine\src\prepared.rs:233:0) |
| 880 | 2.7% | 44 | trixdb_sql::frontend_compiler::direct::impl$7::clone (src\frontend_compiler\direct.rs:55:0) | trixdb_sql::frontend_compiler::direct::oracle_prepared_plan (src\frontend_compiler\direct.rs:537:0) |
| 669 | 2.0% | 95 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:844:0) | trixdb_ir::expr::arena::BoundExpr::column (src\expr\arena.rs:1006:0) |
| 446 | 1.3% | 26 | trixdb_ir::expr::arena::BoundExpr::leaf (src\expr\arena.rs:844:0) | trixdb_ir::expr::arena::BoundExpr::literal (src\expr\arena.rs:972:0) |
| 444 | 1.3% | 9 | trixdb_ir::expr::arena::BoundExpr::assemble<array$<trixdb_ir::expr::arena::BoundExpr,2> > (src\expr\arena.rs:817:0) | trixdb_dialect_oracle::typing::complete_tree<trixdb_dialect_oracle::typing::RuntimeHost> (trixdb-dia |
| 444 | 1.3% | 9 | trixdb_ir::expr::arena::BoundExpr::assemble (src\expr\arena.rs:817:0) | trixdb_ir::expr::arena::ExprRef::try_rebuild<trixdb_dialect_oracle::typing::complete_tree::closure_e |
| 440 | 1.3% | 7 | trixdb_engine::result::ContextFingerprint::to_bind_key (trixdb-engine\src\result.rs:285:0) | trixdb_engine::session::Session::validate_handle_generation (trixdb-engine\src\prepared.rs:765:0) |

## oracle-top_n_sort

Total 579,126 allocations, 84,634 KiB (2,632 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 198,000 | 34.2% | 46,406 | trixdb_storage::key_codec::decode_row_projected_into (trixdb-storage\src\key_codec.rs:1023:0) | trixdb_rowstore::encode::decode_scanned_row_into (trixdb-rowstore\src\encode.rs:38:0) |
| 120,120 | 20.7% | 22,522 | trixdb_executor::operators::filter::impl$4::next_into (src\operators\filter.rs:175:0) | trixdb_executor::operators::sort::SortExec::initialize (src\operators\sort.rs:646:0) |
| 86,680 | 15.0% | 1,601 | trixdb_executor::scan::LazyScan::refill_rows (trixdb-executor\src\scan.rs:1689:0) | trixdb_executor::scan::LazyScan::next_row_into (trixdb-executor\src\scan.rs:1320:0) |
| 43,560 | 7.5% | 213 | trixdb_storage::memory_tree::Tree::scan (trixdb-storage\src\memory_tree.rs:236:0) | trixdb_storage::kv::impl$3::visit (trixdb-storage\src\kv.rs:329:0) |
| 43,560 | 7.5% | 2,722 | trixdb_storage::memory_tree::Tree::scan (trixdb-storage\src\memory_tree.rs:227:0) | trixdb_storage::kv::impl$3::visit (trixdb-storage\src\kv.rs:329:0) |
| 43,560 | 7.5% | 213 | trixdb_executor::scan::LazyScan::refill_rows (trixdb-executor\src\scan.rs:1640:0) | trixdb_executor::scan::LazyScan::next_row_into (trixdb-executor\src\scan.rs:1320:0) |
| 8,800 | 1.5% | 103 | trixdb_core::types::impl$36::fmt (trixdb-core\src\types.rs:320:0) | query_patterns::run_pattern::closure$1 (src\bin\query_patterns.rs:675:0) |
| 2,420 | 0.4% | 151 | trixdb_executor::volcano::runtime::RowBuf::with_capacity (src\volcano\runtime.rs:110:0) | trixdb_executor::volcano::runtime::Executor::next_row<trixdb_executor::operators::filter::LimitExec> |
| 1,989 | 0.3% | 141 | trixdb_sql::frontend_compiler::compiled::open_node (src\frontend_compiler\compiled.rs:599:0) | trixdb_sql::frontend_compiler::compiled::open_clauses (src\frontend_compiler\compiled.rs:336:0) |
| 1,760 | 0.3% | 30 | trixdb_core::types::impl$41::clone (trixdb-core\src\types.rs:452:0) | trixdb_executor::operators::sort::SortExec::new (src\operators\sort.rs:515:0) |
| 1,540 | 0.3% | 2,619 | trixdb_executor::scan::LazyScan::refill_rows (trixdb-executor\src\scan.rs:1687:0) | trixdb_executor::scan::LazyScan::next_row_into (trixdb-executor\src\scan.rs:1320:0) |
| 1,540 | 0.3% | 5,239 | trixdb_executor::scan::impl$2::refill_rows::closure$0 (trixdb-executor\src\scan.rs:1666:0) | trixdb_storage::kv::impl$3::visit (trixdb-storage\src\kv.rs:330:0) |
| 1,326 | 0.2% | 76 | trixdb_sql::frontend_compiler::compiled::open_scan (src\frontend_compiler\compiled.rs:1039:0) | trixdb_sql::frontend_compiler::compiled::open_node (src\frontend_compiler\compiled.rs:431:0) |
| 1,320 | 0.2% | 694 | trixdb_executor::operators::sort::SortExec::initialize (src\operators\sort.rs:646:0) | trixdb_executor::operators::sort::impl$7::next_into (src\operators\sort.rs:786:0) |
| 1,105 | 0.2% | 7 | trixdb_core::types::impl$41::clone (trixdb-core\src\types.rs:452:0) | trixdb_sql::frontend_compiler::compiled::open_selection (src\frontend_compiler\compiled.rs:1158:0) |

## oracle-upsert_commit

Total 1,151,083 allocations, 157,510 KiB (5,232 allocations per execution).

| allocs | share | KiB | site | via |
|---|---|---|---|---|
| 440,000 | 38.2% | 6,821 | trixdb_storage::kv::impl$3::scan::closure$0 (trixdb-storage\src\kv.rs:309:0) | enum2$<core::option::Option<tuple$<alloc::sync::Arc<slice2$<u8>,alloc::alloc::Global>,alloc::sync::A |
| 220,000 | 19.1% | 20,625 | trixdb_engine::dml::merge_tracked (trixdb-engine\src\dml.rs:2765:0) | trixdb_engine::execution::StatementEnv::dispatch (trixdb-engine\src\execution.rs:194:0) |
| 220,000 | 19.1% | 27,500 | trixdb_storage::key_codec::decode_row_into (trixdb-storage\src\key_codec.rs:945:0) | trixdb_storage::key_codec::decode_row (trixdb-storage\src\key_codec.rs:926:0) |
| 220,000 | 19.1% | 27,500 | trixdb_ir::expr::oracle::eval (expr\oracle\mod.rs:304:0) | trixdb_ir::expr::functions::eval_scalar (src\expr\functions.rs:327:0) |
| 1,980 | 0.2% | 24,592 | trixdb_executor::scan::scan_table_rows (trixdb-executor\src\scan.rs:269:0) | trixdb_engine::dml::merge_tracked (trixdb-engine\src\dml.rs:2747:0) |
| 1,980 | 0.2% | 21,079 | trixdb_storage::kv::impl$3::scan (trixdb-storage\src\kv.rs:310:0) | trixdb_storage::txn::merged_scan (trixdb-storage\src\txn.rs:3369:0) |
| 1,980 | 0.2% | 21,079 | trixdb_storage::txn::merged_scan (trixdb-storage\src\txn.rs:3370:0) | trixdb_storage::txn::FrozenReadView::scan (trixdb-storage\src\txn.rs:3717:0) |
| 880 | 0.1% | 28 | trixdb_sql::frontend_compiler::compiled::open_node (src\frontend_compiler\compiled.rs:599:0) | trixdb_sql::frontend_compiler::compiled::open_clauses (src\frontend_compiler\compiled.rs:336:0) |
| 880 | 0.1% | 138 | trixdb_executor::operators::filter::RownumExec::new (src\operators\filter.rs:400:0) | trixdb_executor::physical::build_node (trixdb-executor\src\physical.rs:377:0) |
| 880 | 0.1% | 6 | trixdb_catalog::catalog::CatalogState::table (trixdb-catalog\src\catalog.rs:1520:0) | trixdb_engine::prepared::object_version_matches (trixdb-engine\src\prepared.rs:233:0) |
| 880 | 0.1% | 5 | trixdb_catalog::catalog::CatalogState::view (trixdb-catalog\src\catalog.rs:1615:0) | trixdb_engine::prepared::object_version_matches (trixdb-engine\src\prepared.rs:219:0) |
| 880 | 0.1% | 5 | trixdb_catalog::catalog::CatalogState::synonym (trixdb-catalog\src\catalog.rs:1702:0) | trixdb_engine::prepared::object_version_matches (trixdb-engine\src\prepared.rs:0:0) |
| 880 | 0.1% | 5 | trixdb_catalog::catalog::CatalogState::table (trixdb-catalog\src\catalog.rs:1520:0) | trixdb_engine::prepared::object_version_matches (trixdb-engine\src\prepared.rs:218:0) |
| 880 | 0.1% | 138 | trixdb_sql::frontend_compiler::compiled::open_selection (src\frontend_compiler\compiled.rs:1158:0) | trixdb_sql::frontend_compiler::compiled::open_node (src\frontend_compiler\compiled.rs:499:0) |
| 880 | 0.1% | 55 | trixdb_dialect_oracle::dictionary::OracleCursor::open (trixdb-dialect-oracle\src\dictionary.rs:1722:0) | trixdb_dialect_oracle::dictionary::impl$3::open (trixdb-dialect-oracle\src\dictionary.rs:2887:0) |
