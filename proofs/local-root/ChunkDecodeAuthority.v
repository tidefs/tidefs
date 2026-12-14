(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

Inductive origin := Direct | Redirect.

(* The caller has already checked the checksum of the stored bytes. For a
   redirect these bytes name the canonical key, not the canonical body. *)
Definition may_decode kind identity_ok :=
  match kind with Direct => identity_ok | Redirect => true end.

Definition may_return kind fingerprint_ok :=
  match kind with Direct => true | Redirect => fingerprint_ok end.

Definition before_split kind identity_ok fingerprint_ok (decoded : option nat) :=
  match decoded with
  | Some len =>
      if may_return kind fingerprint_ok && may_decode kind identity_ok
      then Some len else None
  | None => None
  end.

Definition after_split kind identity_ok fingerprint_ok (decoded : unit -> option nat) :=
  if may_decode kind identity_ok then
    match decoded tt with
    | Some len => if may_return kind fingerprint_ok then Some len else None
    | None => None
    end
  else None.

Theorem same_outcome_after_moving_the_identity_check kind identity_ok fingerprint_ok decoded :
  after_split kind identity_ok fingerprint_ok decoded =
  before_split kind identity_ok fingerprint_ok (decoded tt).
Proof.
  unfold after_split, before_split.
  destruct kind, identity_ok, fingerprint_ok; simpl; destruct (decoded tt); reflexivity.
Qed.

Theorem mismatched_direct_frame_does_not_depend_on_the_codec fp codec :
  after_split Direct false fp codec = None.
Proof. reflexivity. Qed.

Theorem redirect_requires_the_canonical_fingerprint identity_ok codec :
  after_split Redirect identity_ok false codec = None.
Proof. unfold after_split; simpl; destruct (codec tt); reflexivity. Qed.

Theorem redirect_can_use_a_frame_written_for_another_identity len :
  after_split Redirect false true (fun _ => Some len) = Some len.
Proof. reflexivity. Qed.

Theorem either_path_returns_only_the_codec_output kind identity_ok fp codec len :
  after_split kind identity_ok fp codec = Some len -> codec tt = Some len.
Proof.
  unfold after_split.
  destruct kind, identity_ok, fp; simpl; try discriminate;
    destruct (codec tt); simpl; congruence.
Qed.
