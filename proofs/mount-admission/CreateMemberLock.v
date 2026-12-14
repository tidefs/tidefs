(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)

From Stdlib Require Import Bool List.
Import ListNotations.
(* The OS observes acquisition, contention or another lock error. Neither
   refusal carries the identity of the holder. A format write is only
   permitted after the first pass has acquired the entire member roster. *)
Inductive lock_result := Acquired | WouldBlock | LockError.
Inductive decision := FormatAllowed | Busy | LockFailed.

Fixpoint admit (members : list lock_result) : decision :=
  match members with
  | nil => FormatAllowed
  | Acquired :: rest => admit rest
  | WouldBlock :: _ => Busy
  | LockError :: _ => LockFailed
  end.

Definition may_write (members : list lock_result) : bool :=
  match admit members with FormatAllowed => true | _ => false end.

Theorem first_unacquired_member_refuses rest :
  admit (WouldBlock :: rest) = Busy /\
  admit (LockError :: rest) = LockFailed.
Proof. simpl; auto. Qed.

Theorem acquired_members_do_not_authorize_an_incomplete_roster n rest :
  admit rest <> FormatAllowed ->
  may_write (List.repeat Acquired n ++ rest) = false.
Proof.
  unfold may_write. induction n; simpl.
  - destruct (admit rest); congruence.
  - exact IHn.
Qed.

Print Assumptions first_unacquired_member_refuses.
Print Assumptions acquired_members_do_not_authorize_an_incomplete_roster.

Definition reports_create_not_started (members : list lock_result) : bool :=
  match admit members with FormatAllowed => false | _ => true end.

Theorem member_lock_refusal_truthfully_reports_not_started members :
  reports_create_not_started members = true -> may_write members = false.
Proof. unfold reports_create_not_started, may_write. destruct (admit members); congruence. Qed.

Print Assumptions member_lock_refusal_truthfully_reports_not_started.

(* Path preflight carries no write authority. The media kind comes from the
   descriptor that will receive writes; that descriptor stays open. *)
Inductive opened_media := BlockDevice | RegularFile | Unsupported.

Definition admits_opened_media allow_files kind :=
  match kind with
  | BlockDevice => true
  | RegularFile => allow_files
  | Unsupported => false
  end.

(* All earlier media and lock checks must pass before publishing an envelope
   or writing any member. Other provisioning prerequisites are independent. *)
Definition passes_descriptor_admission allow_files members locks :=
  andb (forallb (admits_opened_media allow_files) members) (may_write locks).

Theorem provisioning_requires_admitted_opened_media allow_files members locks kind :
  passes_descriptor_admission allow_files members locks = true ->
  In kind members -> admits_opened_media allow_files kind = true.
Proof.
  unfold passes_descriptor_admission.
  intros Pass Present. apply Bool.andb_true_iff in Pass as [Media _].
  apply forallb_forall with (x := kind) in Media; assumption.
Qed.

Corollary regular_member_requires_explicit_development_mode members locks :
  In RegularFile members -> passes_descriptor_admission false members locks = false.
Proof.
  intro Present. destruct (passes_descriptor_admission false members locks) eqn:Pass;
    [|reflexivity].
  discriminate (provisioning_requires_admitted_opened_media _ _ _ _ Pass Present).
Qed.

Print Assumptions provisioning_requires_admitted_opened_media.
Print Assumptions regular_member_requires_explicit_development_mode.
