(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

Inductive incoming := Legacy | Park | Refuse | Reserve.

(* The wake prompts this decision again. It conveys no range, authorization
   or credit of its own. A parked request owns only input and reply credit. *)
Definition admit (eligible authority : bool) (active parked : nat) :=
  if negb authority then Refuse else
  if negb eligible then Legacy else
  if active <? 2 then Reserve else
  if parked <? 2 then Park else Refuse.

Theorem no_legacy_fallback_at_saturation active parked :
  2 <= active -> admit true true active parked <> Legacy.
Proof.
  intros H. unfold admit. simpl negb.
  assert (E : (active <? 2) = false) by (apply Nat.ltb_ge; exact H).
  rewrite E. destruct (parked <? 2); discriminate.
Qed.

Theorem reserve_requires_live_authority eligible authority active parked :
  admit eligible authority active parked = Reserve ->
  authority = true /\ eligible = true /\ active < 2.
Proof.
  destruct authority, eligible; unfold admit; simpl negb; try discriminate.
  destruct (active <? 2) eqn:E.
  - apply Nat.ltb_lt in E. auto.
  - destruct (parked <? 2); discriminate.
Qed.

Theorem park_never_overcommits_reply_credit active parked :
  admit true true active parked = Park -> S parked <= 2.
Proof.
  unfold admit. simpl negb. destruct (active <? 2); try discriminate.
  destruct (parked <? 2) eqn:E; try discriminate.
  apply Nat.ltb_lt in E. auto.
Qed.
Print Assumptions reserve_requires_live_authority.
Print Assumptions park_never_overcommits_reply_credit.
