(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* One mapping and one write grant. Body validation and exact selector
   recovery are premises of the transitions, not properties of the digest. *)
From Stdlib Require Import Arith.

Inductive Owner := Old | Issued | Hidden | Exposed | Selected | Fenced.
Inductive View := Live | Retained.
Inductive Birth := Prior | Replacement.

Definition target view owner : option Birth :=
  match view, owner with
  | _, Fenced => None
  | Retained, _ | Live, Old => Some Prior
  | Live, Exposed | Live, Selected => Some Replacement
  | Live, Issued | Live, Hidden => None
  end.

Definition reply view owner (pinned : Birth) exact : option Birth :=
  match target view owner, pinned, exact with
  | Some Prior, Prior, true => Some Prior
  | Some Replacement, Replacement, true => Some Replacement
  | _, _, _ => None
  end.

Definition recover normal_verified := if normal_verified : bool then Replacement else Prior.
Definition discardable owner := match owner with Hidden => true | _ => false end.

Inductive Step : Owner -> Owner -> Prop :=
| reserve : Step Old Issued
| collect : Step Issued Hidden
| expose : Step Hidden Exposed
| discard : Step Hidden Old
| publish_hidden : Step Hidden Selected
| publish_exposed : Step Exposed Selected
| error : Step Exposed Fenced.

Theorem uncollected_placement_is_not_readable :
  target Live Issued = None /\ target Live Hidden = None.
Proof. auto. Qed.

Theorem exposed_body_does_not_change_retained_or_cold :
  reply Live Exposed Replacement true = Some Replacement /\
  reply Retained Exposed Replacement true = None /\
  reply Retained Exposed Prior true = Some Prior /\ recover false = Prior.
Proof. auto. Qed.

Theorem exposure_rejects_an_old_pin_and_handoff_keeps_the_new_pin :
  reply Live Exposed Prior true = None /\
  reply Live Selected Replacement true = reply Live Exposed Replacement true.
Proof. auto. Qed.

Theorem no_rollback_or_unverified_reply : forall next,
  Step Exposed next ->
  next <> Old /\ discardable next = false /\ reply Live next Replacement false = None.
Proof. intros next H; inversion H; subst; repeat split; discriminate. Qed.

Theorem fence_refuses_any_reply : forall view pin exact,
  reply view Fenced pin exact = None.
Proof. intros [] [] []; reflexivity. Qed.
