(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)

(* One current root version. [current_auth] abstracts validation of the
   current transcript and its root/manifest digests. It assumes domain
   separation and unforgeability: old records cannot authenticate as current.
   [ranked] is the list after media admission and the future-version fence.
   The model does not check the fence, bytes, MAC, durable writes or quorum. *)
Section Layout.
  Variable current : nat.
  Record candidate := {
    root_version : nat;
    current_auth : bool;
    dependencies_valid : bool
  }.
  Definition can_open (r : candidate) : Prop :=
    root_version r = current /\ current_auth r = true /\ dependencies_valid r = true.
  Definition publish (durable : bool) : option candidate :=
    if durable then Some (Build_candidate current true true) else None.

  (* Selection may skip damaged or incomplete roots, never open one. *)
  Inductive recover : list candidate -> candidate -> Prop :=
    | checked_first r tail : can_open r -> recover (r :: tail) r
    | skip_invalid r chosen tail :
        ~ can_open r -> recover tail chosen -> recover (r :: tail) chosen.

  Theorem published_root_uses_current_version_and_opens durable r :
    publish durable = Some r -> can_open r.
  Proof.
    unfold publish. destruct durable; [|discriminate].
    intro H. inversion H; subst. unfold can_open; auto.
  Qed.

  Definition stale r := root_version r <> current \/ current_auth r = false.

  Theorem either_stale_version_or_stale_transcript_is_refused r :
    stale r -> ~ can_open r.
  Proof.
    intros [Version | Auth] [Current [Valid _]].
    - exact (Version Current).
    - rewrite Auth in Valid. discriminate.
  Qed.

  Theorem recovered_root_has_current_authority ranked r :
    recover ranked r -> can_open r.
  Proof. intro H. induction H; assumption. Qed.

  Inductive stale_only : list candidate -> Prop :=
    | stale_empty : stale_only nil
    | stale_cons r tail : stale r -> stale_only tail -> stale_only (r :: tail).

  Theorem stale_only_media_does_not_open ranked :
    stale_only ranked -> forall r, ~ recover ranked r.
  Proof.
    intro H. induction H as [|r tail Stale _ IH]; intros chosen Select.
    - inversion Select.
    - inversion Select; subst.
      + eapply either_stale_version_or_stale_transcript_is_refused; eassumption.
      + eapply IH; eassumption.
  Qed.

  Theorem incomplete_successor_preserves_checked_predecessor next prev rest :
    dependencies_valid next = false -> can_open prev ->
    recover (next :: prev :: rest) prev.
  Proof.
    intros Incomplete Previous. apply skip_invalid.
    - intros [_ [_ Valid]]. rewrite Incomplete in Valid. discriminate.
    - now apply checked_first.
  Qed.
End Layout.

Print Assumptions published_root_uses_current_version_and_opens.
Print Assumptions either_stale_version_or_stale_transcript_is_refused.
Print Assumptions recovered_root_has_current_authority.
Print Assumptions stale_only_media_does_not_open.
Print Assumptions incomplete_successor_preserves_checked_predecessor.
