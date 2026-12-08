(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import PeanoNat Bool Lia.

(* One classic writable dm snapshot, not a TideFS dataset snapshot. Charge
   only distinct chunks, with metadata excluded from the usable budget.
   A multi-chunk write can partially fill the copy area before failing. We
   observe the end state, not the contents of the invalid snapshot. *)
Inductive copy_state := Active (used : nat) | Invalid.
Inductive result := Completed | IoError.
Definition write (budget fresh : nat) (s : copy_state) : copy_state * result :=
  match s with
  | Invalid => (Invalid, IoError)
  | Active used =>
      if used + fresh <=? budget then (Active (used + fresh), Completed)
      else (Invalid, IoError)
  end.
Definition read (s : copy_state) : result :=
  match s with Active _ => Completed | Invalid => IoError end.

Theorem admitted_write budget fresh used :
  used + fresh <= budget ->
  write budget fresh (Active used) = (Active (used + fresh), Completed).
Proof. unfold write. intros H. now rewrite (proj2 (Nat.leb_le _ _) H). Qed.

Theorem overflow_invalidates budget fresh used :
  budget < used + fresh -> write budget fresh (Active used) = (Invalid, IoError).
Proof. unfold write. intros H. now rewrite (proj2 (Nat.leb_gt _ _) H). Qed.

Theorem invalid_remains_unreadable budget fresh :
  write budget fresh Invalid = (Invalid, IoError) /\ read Invalid = IoError.
Proof. easy. Qed.

Record observation := Observe {
  prefix : result;
  prefix_bytes_match : bool;
  overflow : result;
  invalid_after_overflow : bool;
  later_read : result;
  origin_bytes_match : bool;
  no_kernel_warning : bool
}.

(* The buffered 081 row itself only checks the kernel log. This stronger
   direct-I/O companion insists on both discrimination and isolation. *)
Definition accepts o :=
  match prefix o, overflow o, later_read o with
  | Completed, IoError, IoError =>
      prefix_bytes_match o && invalid_after_overflow o &&
      origin_bytes_match o && no_kernel_warning o
  | _, _, _ => false
  end.

Theorem admitted_prefix_then_overflow budget first next :
  first <= budget < first + next ->
  write budget first (Active 0) = (Active first, Completed) /\
  write budget next (Active first) = (Invalid, IoError) /\ read Invalid = IoError.
Proof. intros [F O]. split; [now apply admitted_write|]. split; [now apply overflow_invalidates|easy]. Qed.

Theorem accepted_overflow_isolated o : accepts o = true <->
  prefix o = Completed /\ prefix_bytes_match o = true /\
  overflow o = IoError /\ invalid_after_overflow o = true /\
  later_read o = IoError /\ origin_bytes_match o = true /\ no_kernel_warning o = true.
Proof.
  destruct o as [p a w b r c d]. destruct p, w, r; unfold accepts; cbn;
    repeat rewrite andb_true_iff; intuition congruence.
Qed.
