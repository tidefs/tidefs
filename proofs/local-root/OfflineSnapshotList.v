(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* Rows are collected only while the matching exported roster is retained
   under the import claim. The callback has read authority, not activation. *)
Definition inspect {Media Rows : Type} (claimed exported roster : bool)
    (read : Media -> option Rows) (media : Media) : option Rows * Media :=
  if claimed && exported && roster then (read media, media) else (None, media).

Theorem listing_leaves_media_unchanged {Media Rows : Type} claimed exported roster
    (read : Media -> option Rows) media :
  snd (inspect claimed exported roster read media) = media.
Proof. unfold inspect. destruct (claimed && exported && roster); reflexivity. Qed.

Theorem reported_rows_require_claim_and_exact_exported_roster {Media Rows : Type}
    claimed exported roster (read : Media -> option Rows) media rows :
  fst (inspect claimed exported roster read media) = Some rows ->
  claimed = true /\ exported = true /\ roster = true /\ read media = Some rows.
Proof. destruct claimed, exported, roster; cbn; intuition discriminate. Qed.

Print Assumptions listing_leaves_media_unchanged.
Print Assumptions reported_rows_require_claim_and_exact_exported_roster.
