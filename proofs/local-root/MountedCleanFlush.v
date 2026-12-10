(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

Record state := { authority : bool; exact_handle : bool; clean_inode : bool;
                  earlier_inode_work : bool; append_busy : bool }.
Definition clean_flush s :=
  authority s && exact_handle s && clean_inode s && negb (earlier_inode_work s).
Definition complete_clean_flush (s : state) := s.

Theorem no_clean_reply_for_dirty_waiting_or_fenced s :
  clean_flush s = true -> authority s = true /\ exact_handle s = true /\
  clean_inode s = true /\ earlier_inode_work s = false.
Proof. destruct s as [[] [] [] [] []]; simpl; intuition discriminate. Qed.

Theorem independent_of_foreign_append a h c w :
  clean_flush {| authority := a; exact_handle := h; clean_inode := c;
    earlier_inode_work := w; append_busy := true |} =
  clean_flush {| authority := a; exact_handle := h; clean_inode := c;
    earlier_inode_work := w; append_busy := false |}.
Proof. reflexivity. Qed.

Theorem clean_completion_does_not_change_storage s : complete_clean_flush s = s.
Proof. reflexivity. Qed.

Print Assumptions no_clean_reply_for_dirty_waiting_or_fenced.
Print Assumptions independent_of_foreign_append.
Print Assumptions clean_completion_does_not_change_storage.
