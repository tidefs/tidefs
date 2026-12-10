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

(* The provider retains the same open description, not a second credit.
   Owner death closes only its own reference. The following model assumes
   a fixed slot set and descriptor retention through terminal I/O. *)
Definition body_slot_free (issuer provider : bool) :=
  negb (issuer || provider).

Theorem posted_body_survives_issuer_exit :
  body_slot_free false true = false.
Proof. reflexivity. Qed.

Theorem terminal_body_returns_credit :
  body_slot_free false false = true.
Proof. reflexivity. Qed.

From Stdlib Require Import List Lia.
Theorem detached_node_byte_bound (lengths : list nat) slots charge :
  length lengths <= slots ->
  Forall (fun bytes => bytes <= charge) lengths ->
  fold_right Nat.add 0 lengths <= slots * charge.
Proof.
  intros Hslots Hcharge.
  assert (B : forall xs, Forall (fun bytes => bytes <= charge) xs ->
       fold_right Nat.add 0 xs <= length xs * charge).
  { intros xs H. induction H; cbn; lia. }
  eapply Nat.le_trans; [now apply B | now apply Nat.mul_le_mono_r].
Qed.
Print Assumptions detached_node_byte_bound.

(* The incoming borrow is not owned. Reserve and copy are one modeled
   transition; reconciliation borrows the same charged copy. *)
Definition acquire_input (cap used size : nat) : option nat :=
  if used + size <=? cap then Some (used + size) else None.

Theorem no_input_copy_beyond_credit cap used size next :
  acquire_input cap used size = Some next ->
  next = used + size /\ next <= cap.
Proof.
  unfold acquire_input. destruct (used + size <=? cap) eqn:E;
    intro H; inversion H; subst. now apply Nat.leb_le in E.
Qed.

Theorem canceled_input_returns_exact_charge cap used size next :
  acquire_input cap used size = Some next -> next - size = used.
Proof. intro H. apply no_input_copy_beyond_credit in H as [-> _]. lia. Qed.
Print Assumptions canceled_input_returns_exact_charge.

(* Names are not credit identities. The startup set holds open files, so
   a replacement at a known path cannot inherit the original identity. *)
Definition accepts_slot (pinned : list nat) (identity : nat) :=
  existsb (Nat.eqb identity) pinned.

Theorem unpinned_slot_cannot_authorize_body pinned identity :
  ~ In identity pinned -> accepts_slot pinned identity = false.
Proof.
  intro H. unfold accepts_slot. destruct (existsb _ _) eqn:E; auto.
  apply existsb_exists in E as (old & Hin & Heq).
  apply Nat.eqb_eq in Heq. subst old. contradiction.
Qed.
Print Assumptions unpinned_slot_cannot_authorize_body.

(* The provider is serialized on a fixed runtime directory. A crash
   retires the provider, not the clients' generation descriptions. *)
Definition can_start_provider (provider_live : bool) (old_clients : nat) :=
  negb provider_live && (old_clients =? 0).

Theorem crash_does_not_release_old_client_generation old_clients :
  0 < old_clients -> can_start_provider false old_clients = false.
Proof. destruct old_clients; cbn; lia. Qed.

Theorem replacement_requires_empty_generation provider_live old_clients :
  can_start_provider provider_live old_clients = true ->
  provider_live = false /\ old_clients = 0.
Proof.
  unfold can_start_provider. rewrite andb_true_iff, negb_true_iff, Nat.eqb_eq.
  auto.
Qed.
Print Assumptions replacement_requires_empty_generation.
