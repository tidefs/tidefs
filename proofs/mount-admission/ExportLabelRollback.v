(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool.
Import ListNotations.

(* One entry per captured label copy. A write error is uncertain: it can
   leave any prefix changed. The current attempt joins the earlier ones before
   the write, so all of them are included in rollback under the Pool claim. *)
Inductive copy_state := Prior | Exported | PartlyWritten.

Definition failure_image (written : list copy_state) after untouched :=
  written ++ after :: untouched.
Definition restore_copy (confirmed : bool) (observed : copy_state) :=
  if confirmed then Prior else observed.
Definition rollback confirmed (written : list copy_state) after untouched :=
  map (restore_copy confirmed) (written ++ [after]) ++ untouched.

Theorem failed_attempt_can_change_a_copy written untouched :
  failure_image written PartlyWritten untouched <>
  failure_image written Prior untouched.
Proof.
  unfold failure_image. intro H. apply app_inv_head in H. discriminate.
Qed.

(* Confirmation is meaningful only after restoring, syncing and comparing
   every attempted copy to its saved bytes. The unattempted suffix is not
   part of rollback. This does not model a power cut during those calls. *)
Theorem confirmed_rollback_restores_attempted_prefix written after untouched :
  rollback true written after untouched =
  repeat Prior (S (length written)) ++ untouched.
Proof.
  unfold rollback. rewrite map_app. simpl.
  induction written as [|c rest IH]; simpl; [reflexivity|now rewrite IH].
Qed.

Inductive export_result := ExportFailedRestored | ExportFailedUnconfirmed.
Definition report_rollback (wrote synced reread_exact : bool) :=
  if wrote && synced && reread_exact
  then ExportFailedRestored else ExportFailedUnconfirmed.

Theorem rollback_confirmation_requires_all_three_checks wrote synced exact :
  report_rollback wrote synced exact = ExportFailedRestored ->
  wrote = true /\ synced = true /\ exact = true.
Proof. destruct wrote, synced, exact; simpl; try discriminate. auto. Qed.

Print Assumptions failed_attempt_can_change_a_copy.
Print Assumptions confirmed_rollback_restores_attempted_prefix.
Print Assumptions rollback_confirmation_requires_all_three_checks.

(* An image may compare equal even if a restoration write failed. The
   operator result must still keep that failure distinct from confirmation. *)
Theorem failed_restoration_write_stays_unconfirmed synced exact :
  report_rollback false synced exact = ExportFailedUnconfirmed.
Proof. reflexivity. Qed.

Print Assumptions failed_restoration_write_stays_unconfirmed.
