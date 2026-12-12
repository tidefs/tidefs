(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Lists.List Lia.
Import ListNotations.

(* The parsed layout is from the authenticated manifest of the held export.
   None in that layout denotes a hole. Failure to read a present row does not
   denote a hole. The lower port assumes exact identity, receipt and checksum
   checks; this model does not verify the storage decoder or the Linux VFS. *)
Section Content.
Context {Reference Byte : Type}.
Variable zero : Byte.
Variable layout : nat -> option Reference.
Variable read_verified : Reference -> option Byte.
Variable file_size : nat.

Definition read_byte offset :=
  match layout offset with
  | None => Some zero
  | Some row => read_verified row
  end.

Fixpoint read_bytes offset count :=
  match count with
  | 0 => Some []
  | S n =>
      match read_byte offset, read_bytes (S offset) n with
      | Some x, Some xs => Some (x :: xs)
      | _, _ => None
      end
  end.

Definition read_range offset count :=
  read_bytes offset (Nat.min count (file_size - offset)).

Theorem no_fallback_on_bad_present_row offset row :
  layout offset = Some row -> read_verified row = None ->
  read_byte offset = None.
Proof. unfold read_byte. now intros -> ->. Qed.

Theorem read_bytes_exact offset count bytes :
  read_bytes offset count = Some bytes ->
  length bytes = count /\
  forall i b, nth_error bytes i = Some b -> read_byte (offset + i) = Some b.
Proof.
  revert offset bytes. induction count as [|n IH]; intros offset bytes;
    simpl.
  - intros H. inversion H; subst. split; [reflexivity|].
    now destruct i.
  - destruct (read_byte offset) eqn:B; [|discriminate].
    destruct (read_bytes (S offset) n) eqn:R; [|discriminate].
    intros H. inversion H; subst. specialize (IH _ _ R) as [L P].
    split; [now simpl; rewrite L |].
    intros [|i] value N; simpl in N.
    + injection N as <-. now rewrite Nat.add_0_r.
    + replace (offset + S i) with (S offset + i) by lia. now apply P.
Qed.

Theorem read_range_stays_within_eof offset count bytes :
  read_range offset count = Some bytes ->
  forall i b, nth_error bytes i = Some b -> offset + i < file_size.
Proof.
  unfold read_range. intros Read i b Present.
  apply read_bytes_exact in Read as [L _].
  assert (i < length bytes) as In.
  { apply nth_error_Some. now rewrite Present. }
  rewrite L in In. pose proof (Nat.le_min_r count (file_size - offset)). lia.
Qed.
End Content.
