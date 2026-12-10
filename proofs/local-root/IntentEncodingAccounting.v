(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Arith.PeanoNat.
Import ListNotations.

(* The canonical inode writer validates the payload. The entry writer leaves
   room for the length and then fills it with the actual emitted byte count.
   Headers and the encoding of lengths stand for exact existing wire bytes. *)
Section EntryEncoding.
Context {byte : Type}.
Variable encode_length : nat -> list byte.

Definition old_entry (header : list byte) (inode : option (list byte)) :=
  option_map (fun bytes => header ++ encode_length (length bytes) ++ bytes) inode.

Definition inline_entry (header : list byte) (inode : option (list byte)) :=
  match inode with
  | None => None
  | Some bytes =>
      let body_end := length (header ++ bytes) in
      Some (header ++ encode_length (body_end - length header) ++ bytes)
  end.

Theorem length_backfill_preserves_wire_and_refusal : forall header inode,
  inline_entry header inode = old_entry header inode.
Proof.
  intros header [bytes|]; simpl; [|reflexivity].
  rewrite length_app, Nat.add_comm, Nat.add_sub. reflexivity.
Qed.

Definition queue (used : nat) (encoded : option (list byte)) :=
  option_map (fun bytes => (used + length bytes, bytes)) encoded.

Corollary one_encoding_preserves_charged_bytes_and_payload : forall used header inode,
  queue used (inline_entry header inode) = queue used (old_entry header inode).
Proof. intros. now rewrite length_backfill_preserves_wire_and_refusal. Qed.
End EntryEncoding.
