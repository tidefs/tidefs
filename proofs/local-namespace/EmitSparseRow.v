(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String Numbers.DecimalString Lists.List.
Require Import SparseRow.
Local Open Scope string_scope.
Definition both (a b : string) := a ++ " && " ++ b.
Definition either (a b : string) := "(" ++ a ++ " || " ++ b ++ ")".
Definition choose (p yes no : string) := "if " ++ p ++ " {
    " ++ yes ++ "
} else {
    " ++ no ++ "
}".
Definition dec n := NilZero.string_of_uint (Nat.to_uint n).
(* Derive the slices, field widths and output stride from the model row. *)
Definition layout := hole_row BinNums.N0.
Definition lo := List.length (address layout).
Definition hi := (lo + List.length (extent layout))%nat.
Definition end_tag := (hi + List.length (tag layout))%nat.
Definition width := List.length (bytes layout).
Definition span a b := "row[" ++ dec a ++ ".." ++ dec b ++ "]".
Definition zero_field a b := span a b ++ " == [0; " ++ dec (b-a)%nat ++ "]".
Definition render_chunk := route_with both choose
  ("Self::Hole(u32::from_le_bytes(" ++ span lo hi ++ ".try_into().unwrap()))")
  "Self::Data(decode_ref_since(row, member, n, revision, |v| key(id, n, v, Kind::Data, i))?)"
  "return Err(Error::InvalidNamespace)" (zero_field hi end_tag) (zero_field 0 lo) (zero_field end_tag width).
Definition render_span := span_with both either "len > 0" "len <= MAX_PAYLOAD" "!interior" "len == MAX_PAYLOAD".
Definition render_hole := "{
    let mut row = [0; " ++ dec width ++ "];
    " ++ span lo hi ++ ".copy_from_slice(&len.to_le_bytes());
    row
}".
Set Printing Width 2000.
Redirect "chunk-select" Eval vm_compute in render_chunk.
Redirect "chunk-span" Eval vm_compute in render_span.
Redirect "hole-row" Eval vm_compute in render_hole.
