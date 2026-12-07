(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool List.
Import ListNotations.

(* One off-target key after the current placement receipts have synced on
   the owning member. For the admitted standalone raw carrier, the selected
   index and recovered live presence agree. Its history can contain older
   puts sealed behind a delete; absence does not mean there was never a put. *)
Inductive record := Put | Delete.
Definition apply_record (_ : bool) r := match r with Put => true | Delete => false end.
Definition recover h := fold_left apply_record h false.
Definition published_cleanup h := h ++ [Delete].
Definition cleanup standalone_raw indexed h :=
  if standalone_raw && negb indexed then h else published_cleanup h.

Theorem skip_preserves_recovered_absence h : recover h = false ->
  recover (cleanup true false h) = recover (published_cleanup h).
Proof. unfold cleanup, recover, published_cleanup; simpl. rewrite fold_left_app. simpl. auto. Qed.

Theorem present_keeps_existing_cleanup standalone_raw h :
  cleanup standalone_raw true h = published_cleanup h.
Proof. destruct standalone_raw; reflexivity. Qed.

Theorem other_carriers_keep_existing_cleanup indexed h :
  cleanup false indexed h = published_cleanup h.
Proof. reflexivity. Qed.

Example no_resurrection_after_prior_tombstone : recover (cleanup true false [Put; Delete]) = false.
Proof. reflexivity. Qed.
