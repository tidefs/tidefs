(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Strings.String Strings.Ascii Lists.List.
Require Import FileProducer ReceiptABI.
Import ListNotations.
Local Open Scope string_scope.
(* Trusted rendering of this small, straight-line effect language. No policy
   in the renderer decides whether to advance or when to perform a check. *)
Definition rust_stmt i := match i with
  | Try WriterCheck => "self.require_writer()?;"
  | Quarantine => "self.fenced = true;"
  | Try Write => "self.member.file.write_all_at(image, placement.offset)?;"
  | Try Sync => "sync(&self.member.file)?;"
  | Try Readback => "self.member.file.read_exact_at(&mut seen, placement.offset)?;"
  | Try Verify => "verify(&placement.frame, &seen)?;"
  | Try Compare => "if &seen != image { return Err(Error::ReadbackMismatch); }"
  | CheckSealed => "check_sealed_readback(&placement.frame, image, &seen)?;"
  | Advance => "self.consume_slot(placement.offset);"
  | Release => "self.fenced = false;" end.
Definition nl := String (ascii_of_nat 10) "".
Fixpoint emit (code:list instruction) : string := match code with
  | [] => "    Ok(placement)" ++ nl
  | i::rest => "    " ++ rust_stmt i ++ nl ++ emit rest end.
Definition rust := "{" ++ nl ++ "    let mut seen = [0; FRAME_BYTES];" ++ nl ++ emit program ++ "}".
Set Printing Width 10000.
Redirect "file-producer" Eval vm_compute in rust.

Definition rust_chunk s := match s with
  | SessionLE => "b.session.get().to_le_bytes()" | OperationLE => "b.operation.get().to_le_bytes()"
  | TicketLE => "b.ticket.get().to_le_bytes()" | HandleLE => "b.handle.get().to_le_bytes()"
  | DigestRaw => "b.placement.frame.digest" end.
Fixpoint chain (sources:list source) : string := match sources with
  | [] => "" | s::rest => nl ++ "        .chain(" ++ rust_chunk s ++ ")" ++ chain rest end.
Definition rust_wire := "{" ++ nl ++ "    let bytes = core::iter::empty()" ++ chain layout ++ ";" ++ nl ++
  "    let mut record = [0u8; 64];" ++ nl ++ "    for (dst, src) in record.iter_mut().zip(bytes) {" ++ nl ++
  "        *dst = src;" ++ nl ++ "    }" ++ nl ++ "    record" ++ nl ++ "}".
Redirect "receipt-wire" Eval vm_compute in rust_wire.
