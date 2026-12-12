(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Lia.

(* Capacity comes from the allocator, not from the number of live replies.
   Other charges in the same partition are represented by [other]. *)
Definition insert_after_admission (funded : bool) (old new : nat) :=
  if funded then new else old.
Definition release_on_remove (old new : nat) := old - new.

Theorem refused_growth_keeps_existing_charge old new :
  insert_after_admission false old new = old.
Proof. reflexivity. Qed.

Theorem removing_a_reply_without_shrinking_releases_nothing bytes :
  release_on_remove bytes bytes = 0.
Proof. unfold release_on_remove. lia. Qed.

Theorem shrinking_releases_only_this_tables_storage old new other :
  new <= old -> other + old - release_on_remove old new = other + new.
Proof. unfold release_on_remove. lia. Qed.

Print Assumptions refused_growth_keeps_existing_charge.
Print Assumptions removing_a_reply_without_shrinking_releases_nothing.
Print Assumptions shrinking_releases_only_this_tables_storage.
