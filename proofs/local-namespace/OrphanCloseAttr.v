(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* The adapter hands off metadata, not an open handle or a storage pin. *)
Record file_attr := attrs { inode : nat; size : nat; mode : nat; mtime : nat; links : nat }.

Definition final_close (local_linux last_close released : bool) (refs : nat)
    (saved : option file_attr) (final : file_attr) : option file_attr :=
  match saved with
  | None => None
  | Some _ =>
      if local_linux && last_close && released && negb (refs =? 0) && (links final =? 0)
      then Some final else saved
  end.

Definition forget (remaining : nat) (saved : option file_attr) : option file_attr :=
  if remaining =? 0 then None else saved.

Theorem successful_final_close_uses_latest_attributes refs saved final :
  links final = 0 ->
  final_close true true true (S refs) (Some saved) final = Some final.
Proof. unfold final_close. cbn. now intros ->. Qed.

Theorem nonfinal_failed_or_guest_close_keeps_projection local_linux last_close released refs saved final :
  local_linux = false \/ last_close = false \/ released = false ->
  final_close local_linux last_close released refs saved final = saved.
Proof. unfold final_close. destruct saved, local_linux, last_close, released; simpl; intuition discriminate. Qed.

Theorem final_forget_retires_attributes refs saved final :
  forget 0 (final_close true true true refs saved final) = None.
Proof. reflexivity. Qed.

Theorem final_close_does_not_create_projection local_linux last_close released refs final :
  final_close local_linux last_close released refs None final = None.
Proof. reflexivity. Qed.

Print Assumptions successful_final_close_uses_latest_attributes.
Print Assumptions nonfinal_failed_or_guest_close_keeps_projection.
Print Assumptions final_forget_retires_attributes.
Print Assumptions final_close_does_not_create_projection.

(* The paired ACL observation comes from immediately before release.
   No read result is distinct from a successful read proving no ACL. *)
Inductive access_acl := NoAcl | ExactAcl (bytes : list nat).

Definition finish_acl local_linux last_close released reclaimed (refs : nat)
    (after_removal : bool) (final : file_attr) (observed : option access_acl) :=
  if local_linux && last_close && released && reclaimed && negb (refs =? 0) &&
     after_removal && (links final =? 0)
  then option_map (fun acl => (final, acl)) observed else None.

Theorem final_reclaim_pairs_exact_acl_with_current_attrs refs final acl :
  links final = 0 ->
  finish_acl true true true true (S refs) true final (Some acl) = Some (final, acl).
Proof. unfold finish_acl. cbn. now intros ->. Qed.

Theorem no_acl_pair_without_observation local last released reclaimed refs saved final :
  finish_acl local last released reclaimed refs saved final None = None.
Proof. unfold finish_acl. now destruct (local && last && released && reclaimed &&
  negb (refs =? 0) && saved && (links final =? 0)). Qed.

Theorem acl_pair_requires_final_removal local last released reclaimed refs removed final seen attrs acl :
  finish_acl local last released reclaimed refs removed final seen = Some (attrs, acl) ->
  local = true /\ last = true /\ released = true /\ reclaimed = true /\
  refs <> 0 /\ removed = true /\ links final = 0 /\ final = attrs /\ seen = Some acl.
Proof.
  unfold finish_acl.
  destruct local, last, released, reclaimed, refs, removed, (links final) eqn:Links;
    cbn; try discriminate.
  destruct seen; try discriminate. intros [= <- <-]; intuition congruence.
Qed.

Print Assumptions final_reclaim_pairs_exact_acl_with_current_attrs.
Print Assumptions no_acl_pair_without_observation.
Print Assumptions acl_pair_requires_final_removal.
