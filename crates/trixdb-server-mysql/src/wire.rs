use crate::convert::ToMysqlValue;
use crate::protocol::{Column, ErrorCode, OkResponse, StatusFlags};
use futures_util::io::{AsyncWrite, AsyncWriteExt};
use std::io;

pub struct Wire<W> {
    stream: W,
    seq: u8,
    buffer: Vec<u8>,
    row: Vec<u8>,
}

impl<W: AsyncWrite + Unpin> Wire<W> {
    pub fn new(stream: W) -> Self {
        Self {
            stream,
            seq: 0,
            buffer: Vec::new(),
            row: Vec::new(),
        }
    }
    pub fn sequence(&mut self, seq: u8) {
        self.seq = seq;
    }
    pub async fn send(&mut self, payload: &[u8]) -> io::Result<()> {
        mysqlwire::transport::write_message(&mut self.stream, payload, &mut self.seq).await
    }
    async fn send_buffer(&mut self) -> io::Result<()> {
        mysqlwire::transport::write_message(&mut self.stream, &self.buffer, &mut self.seq).await?;
        self.buffer.clear();
        Ok(())
    }
    pub async fn flush(&mut self) -> io::Result<()> {
        self.stream.flush().await
    }
    async fn ok(&mut self, ok: OkResponse, more: bool) -> io::Result<()> {
        self.buffer.clear();
        let status = if more {
            ok.status_flags | StatusFlags::SERVER_MORE_RESULTS_EXISTS
        } else {
            ok.status_flags
        };
        mysqlwire::handshake::ok(
            &mut self.buffer,
            ok.affected_rows,
            ok.last_insert_id,
            status.bits(),
            ok.warnings,
            b"",
        );
        mysqlwire::output::bytes(&mut self.buffer, ok.info.as_bytes());
        self.send_buffer().await
    }
    pub(crate) async fn error(&mut self, code: ErrorCode, msg: &[u8]) -> io::Result<()> {
        self.buffer.clear();
        mysqlwire::handshake::error(&mut self.buffer, code.code, &code.state, msg);
        self.send_buffer().await
    }
    async fn eof(&mut self, status: StatusFlags, warnings: u16, more: bool) -> io::Result<()> {
        self.buffer.clear();
        let status = if more {
            status | StatusFlags::SERVER_MORE_RESULTS_EXISTS
        } else {
            status
        };
        mysqlwire::resultset::eof(&mut self.buffer, status.bits(), warnings);
        self.send_buffer().await
    }
    async fn columns(
        &mut self,
        columns: &[Column],
        status: StatusFlags,
        warnings: u16,
    ) -> io::Result<()> {
        self.buffer.clear();
        mysqlwire::output::length(&mut self.buffer, columns.len() as u64);
        self.send_buffer().await?;
        for c in columns {
            self.buffer.clear();
            mysqlwire::resultset::column(
                &mut self.buffer,
                &mysqlwire::resultset::Column {
                    schema: b"",
                    table: c.table.as_bytes(),
                    original_table: b"",
                    name: c.column.as_bytes(),
                    original_name: b"",
                    collation: c.collation,
                    length: c.length,
                    type_code: c.coltype as u8,
                    flags: c.colflags.bits(),
                    decimals: c.decimals,
                },
            );
            self.send_buffer().await?;
        }
        self.eof(status, warnings, false).await
    }
}

pub struct InitWriter<'a, W>(&'a mut Wire<W>);
pub struct StatementMetaWriter<'a, W>(&'a mut Wire<W>);
pub struct QueryResultWriter<'a, W> {
    wire: &'a mut Wire<W>,
    binary: bool,
    end: Option<(StatusFlags, u16)>,
}
pub struct RowWriter<'a, W> {
    result: QueryResultWriter<'a, W>,
    columns: &'a [Column],
    row: Vec<u8>,
    index: usize,
}

impl<W: AsyncWrite + Unpin> Wire<W> {
    pub fn query(&mut self, binary: bool) -> QueryResultWriter<'_, W> {
        QueryResultWriter {
            wire: self,
            binary,
            end: None,
        }
    }
    pub fn init(&mut self) -> InitWriter<'_, W> {
        InitWriter(self)
    }
    pub fn statement(&mut self) -> StatementMetaWriter<'_, W> {
        StatementMetaWriter(self)
    }
}

impl<W: AsyncWrite + Unpin> InitWriter<'_, W> {
    pub async fn ok_with(self, ok: OkResponse) -> io::Result<()> {
        self.0.ok(ok, false).await
    }
    pub async fn error(self, code: impl Into<ErrorCode>, msg: &[u8]) -> io::Result<()> {
        self.0.error(code.into(), msg).await
    }
}
impl<W: AsyncWrite + Unpin> StatementMetaWriter<'_, W> {
    pub async fn error(self, code: impl Into<ErrorCode>, msg: &[u8]) -> io::Result<()> {
        self.0.error(code.into(), msg).await
    }
    pub async fn reply(self, id: u32, params: &[Column], columns: &[Column]) -> io::Result<()> {
        let mut payload = vec![0];
        payload.extend_from_slice(&id.to_le_bytes());
        payload.extend_from_slice(&(columns.len() as u16).to_le_bytes());
        payload.extend_from_slice(&(params.len() as u16).to_le_bytes());
        payload.extend_from_slice(&[0, 0, 0]);
        self.0.send(&payload).await?;
        for group in [params, columns] {
            if group.is_empty() {
                continue;
            }
            for c in group {
                payload.clear();
                mysqlwire::resultset::column(
                    &mut payload,
                    &mysqlwire::resultset::Column {
                        schema: b"",
                        table: c.table.as_bytes(),
                        original_table: b"",
                        name: c.column.as_bytes(),
                        original_name: b"",
                        collation: c.collation,
                        length: c.length,
                        type_code: c.coltype as u8,
                        flags: c.colflags.bits(),
                        decimals: c.decimals,
                    },
                );
                self.0.send(&payload).await?;
            }
            self.0.eof(StatusFlags::empty(), 0, false).await?;
        }
        Ok(())
    }
}

impl<'a, W: AsyncWrite + Unpin> QueryResultWriter<'a, W> {
    async fn finalize(&mut self, more: bool) -> io::Result<()> {
        if let Some((status, warnings)) = self.end.take() {
            self.wire.eof(status, warnings, more).await?;
        }
        Ok(())
    }
    pub async fn start_with_status(
        mut self,
        columns: &'a [Column],
        status: StatusFlags,
        warnings: u16,
    ) -> io::Result<RowWriter<'a, W>> {
        self.finalize(true).await?;
        self.wire.columns(columns, status, warnings).await?;
        let row = std::mem::take(&mut self.wire.row);
        Ok(RowWriter {
            result: self,
            columns,
            row,
            index: 0,
        })
    }
    pub async fn completed(mut self, ok: OkResponse) -> io::Result<()> {
        self.finalize(true).await?;
        self.wire.ok(ok, false).await
    }
    pub async fn error(mut self, code: impl Into<ErrorCode>, msg: &[u8]) -> io::Result<()> {
        self.finalize(true).await?;
        self.wire.error(code.into(), msg).await
    }
    pub async fn no_more_results(mut self) -> io::Result<()> {
        self.finalize(false).await
    }
}

impl<'a, W: AsyncWrite + Unpin> RowWriter<'a, W> {
    pub fn write_col<T: ToMysqlValue>(&mut self, value: T) -> io::Result<()> {
        let col = self
            .columns
            .get(self.index)
            .ok_or(io::ErrorKind::InvalidData)?;
        if self.result.binary {
            if self.index == 0 {
                self.row.push(0);
                self.row.resize(1 + (self.columns.len() + 2).div_ceil(8), 0);
            }
            if value.is_null() {
                let bit = self.index + 2;
                self.row[1 + bit / 8] |= 1 << (bit % 8);
            } else {
                value.to_mysql_bin(&mut self.row, col)?;
            }
        } else {
            value.to_mysql_text(&mut self.row)?;
        }
        self.index += 1;
        Ok(())
    }
    pub async fn end_row(&mut self) -> io::Result<()> {
        if self.index != self.columns.len() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        self.result.wire.send(&self.row).await?;
        self.row.clear();
        self.index = 0;
        Ok(())
    }
    pub async fn finish_one_with(
        mut self,
        status: StatusFlags,
        warnings: u16,
    ) -> io::Result<QueryResultWriter<'a, W>> {
        self.result.wire.row = self.row;
        self.result.end = Some((status, warnings));
        Ok(self.result)
    }
    pub async fn finish_with(self, status: StatusFlags, warnings: u16) -> io::Result<()> {
        self.finish_one_with(status, warnings)
            .await?
            .no_more_results()
            .await
    }
    pub async fn finish_error(self, code: impl Into<ErrorCode>, msg: &[u8]) -> io::Result<()> {
        self.result.wire.error(code.into(), msg).await
    }
}
