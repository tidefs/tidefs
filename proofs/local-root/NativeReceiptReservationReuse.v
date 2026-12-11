(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool Lia.

(* One checked, exclusively claimed member. The authenticated marker burns
   through [durable]. Only this live owner can consume that credit: reopening
   forgets its private cursor and skips every potentially exposed receipt.
   Refilling credit never selects a root. Rollover retains the marker. *)
Record custody := State {
  used : nat;
  durable : nat;
  live : bool;
}.
Definition open_at high := State high high true.
Definition fence st := State (used st) (durable st) false.
Definition rotate st : custody := st.
Definition refill st high verified :=
  if live st && verified then State (used st) (Nat.max high (durable st)) true
  else fence st.
Definition can_stage st first last :=
  live st = true /\ used st < first /\ first <= last /\ last <= durable st.

Inductive publish (st : custody) (first last : nat) : bool -> bool -> custody -> Prop :=
| Ack : can_stage st first last -> publish st first last true true (State last (durable st) true)
| PrepareFailed : can_stage st first last -> publish st first last false false (fence st)
| SelectFailed : can_stage st first last -> publish st first last true false (fence st).

Theorem confirmed_refill_never_rewinds st high : live st = true ->
  used (refill st high true) = used st /\ durable st <= durable (refill st high true).
Proof. unfold refill. intros ->. simpl. split; [reflexivity | apply Nat.le_max_r]. Qed.

Theorem failed_refill_cannot_stage st high first last :
  ~ can_stage (refill st high false) first last.
Proof. unfold can_stage, refill. destruct (live st); simpl; intuition discriminate. Qed.

Theorem within_credit_requires_no_new_refill st count max_value :
  live st = true -> 0 < count -> used st + count < max_value ->
  used st + count <= durable st -> can_stage st (S (used st)) (used st + count).
Proof. unfold can_stage. intros Hl Hn Hm Hd. repeat split; try assumption; lia. Qed.

Theorem selectors_require_both_publication_barriers st first last prepared selected out :
  publish st first last prepared selected out -> live out = true ->
  prepared = true /\ selected = true /\ used out = last /\ last <= durable out.
Proof. intros H. inversion H; subst; cbn; try discriminate. unfold can_stage in *. intuition. Qed.

Theorem next_success_has_disjoint_credit st a b next c d :
  publish st a b true true next -> can_stage (rotate next) c d -> b < c.
Proof. intros H. inversion H; subst. unfold rotate, can_stage. cbn. intuition. Qed.

Theorem reopen_never_reuses_potentially_exposed_generations st a b p s out c d :
  publish st a b p s out -> can_stage (open_at (durable out)) c d -> b < c.
Proof. intros H. inversion H; subst; unfold open_at, can_stage in *; cbn in *; lia. Qed.

Theorem exhausted_at_sentinel st max_value : max_value <= S (used st) ->
  ~ exists last, S (used st) <= last /\ last < max_value.
Proof. intros H [last [H1 H2]]. lia. Qed.

Print Assumptions confirmed_refill_never_rewinds.
Print Assumptions failed_refill_cannot_stage.
Print Assumptions within_credit_requires_no_new_refill.
Print Assumptions selectors_require_both_publication_barriers.
Print Assumptions next_success_has_disjoint_credit.
Print Assumptions reopen_never_reuses_potentially_exposed_generations.
Print Assumptions exhausted_at_sentinel.
