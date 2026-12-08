(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* The media bit comes from the label family already selected and verified
   for import. The envelope is a request to enable an unsupported transform. *)
Definition enters_import (envelope encrypted_media : bool) : bool :=
  negb (envelope || encrypted_media).

Inductive outcome : bool -> bool -> bool -> Prop :=
| refused : outcome false false false
| admitted : forall labels_written, outcome true true labels_written.

Theorem unsupported_transform_has_no_import_effects envelope encrypted_media custody labels :
  envelope || encrypted_media = true ->
  outcome (enters_import envelope encrypted_media) custody labels ->
  custody = false /\ labels = false.
Proof. unfold enters_import. intros H. rewrite H. simpl. intros E. inversion E. auto. Qed.
