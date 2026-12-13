(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool List.
Import ListNotations.

(* One Pool. Object slots identify dataset/inode/range; content identifies
   exact logical bytes and shape, including EOF and holes. The owner supplies
   these identities after verification; numeric equality is not a hash proof. *)
Record placement := Placement {
  content : nat;
  receipt : nat;
  birth : nat;
}.

Record authority := Authority {
  owner_epoch : nat;
  policy_revision : nat;
  roster_revision : nat;
}.

Record root := Root {
  context : authority;
  live : nat -> placement;
  retained : list (nat -> placement);
}.

Record plan := Plan {
  context_at_admission : authority;
  slot : nat;
  source : placement;
  destination : placement;
  attempt : nat;
}.

Record verification := Verification {
  verified_attempt : nat;
  readback : placement;
}.

Definition authority_eq (a b : authority) : {a = b} + {a <> b}.
Proof. decide equality; apply Nat.eq_dec. Defined.

Definition placement_eq (a b : placement) : {a = b} + {a <> b}.
Proof. decide equality; apply Nat.eq_dec. Defined.

(* Only the publisher can qualify the exact attempt. The caller still
   supplies post-barrier readback, policy eligibility and exclusive credit
   for this destination (including publication costs), plus a clean source.
   None of those claims follows from copying equal bytes. *)
Definition qualifies (current : root) (p : plan) (verified : verification)
    (clean funded eligible : bool) :=
  if authority_eq (context current) (context_at_admission p) then
  if placement_eq (live current (slot p)) (source p) then
  if placement_eq (readback verified) (destination p) then
    (attempt p =? verified_attempt verified) &&
    (content (source p) =? content (destination p)) &&
    negb (receipt (source p) =? receipt (destination p)) &&
    negb (birth (source p) =? birth (destination p)) && clean && funded && eligible
  else false else false else false.

Definition proposed_root current p :=
  Root (context current)
    (fun k => if k =? slot p then destination p else live current k)
    (retained current).

(* Qualification builds a candidate from the current root; it is not the
   persistence barrier, root selection, or release of either allocation. *)
Definition prepare_selection current p verified clean funded eligible :=
  if qualifies current p verified clean funded eligible
  then Some (proposed_root current p) else None.

Theorem qualification_binds_source_destination_and_policy current p v clean funded eligible :
  qualifies current p v clean funded eligible = true ->
  context current = context_at_admission p /\
  live current (slot p) = source p /\ readback v = destination p /\
  attempt p = verified_attempt v /\ content (source p) = content (destination p) /\
  receipt (source p) <> receipt (destination p) /\ birth (source p) <> birth (destination p) /\
  clean = true /\ funded = true /\ eligible = true.
Proof.
  unfold qualifies.
  destruct (authority_eq (context current) (context_at_admission p)),
    (placement_eq (live current (slot p)) (source p)),
    (placement_eq (readback v) (destination p)); try discriminate.
  repeat rewrite andb_true_iff. rewrite !Nat.eqb_eq, !negb_true_iff, !Nat.eqb_neq.
  intuition.
Qed.

Theorem prepared_patch_preserves_unrelated_changes_and_retained_roots
    current p v clean funded eligible next :
  prepare_selection current p v clean funded eligible = Some next ->
  content (live next (slot p)) = content (live current (slot p)) /\
  (forall k, k <> slot p -> live next k = live current k) /\
  retained next = retained current.
Proof.
  unfold prepare_selection. destruct (qualifies _ _ _ _ _ _) eqn:Q; [|discriminate].
  apply qualification_binds_source_destination_and_policy in Q as [_ [Source [_ [_ [Content _]]]]].
  intros [= <-]. unfold proposed_root. cbn. split.
  - now rewrite Nat.eqb_refl, Source, Content.
  - split; [|reflexivity]. intros k Different. now apply Nat.eqb_neq in Different as ->.
Qed.

Theorem old_readback_cannot_qualify current p v clean funded eligible :
  attempt p <> verified_attempt v \/ readback v <> destination p ->
  prepare_selection current p v clean funded eligible = None.
Proof.
  unfold prepare_selection. destruct (qualifies _ _ _ _ _ _) eqn:Q; [|reflexivity].
  apply qualification_binds_source_destination_and_policy in Q as [_ [_ [Exact [Attempt _]]]].
  intuition.
Qed.

Theorem stale_source_or_authority_cannot_qualify current p v clean funded eligible :
  context current <> context_at_admission p \/
  live current (slot p) <> source p \/ clean = false ->
  prepare_selection current p v clean funded eligible = None.
Proof.
  unfold prepare_selection. destruct (qualifies _ _ _ _ _ _) eqn:Q; [|reflexivity].
  apply qualification_binds_source_destination_and_policy in Q as
    [Authority [Source [_ [_ [_ [_ [_ [Clean _]]]]]]]].
  intuition congruence.
Qed.

Theorem the_same_attempt_cannot_patch_its_selected_successor current p v clean funded eligible next :
  prepare_selection current p v clean funded eligible = Some next ->
  prepare_selection next p v clean funded eligible = None.
Proof.
  unfold prepare_selection. destruct (qualifies current p v clean funded eligible) eqn:Before;
    [|discriminate]. intros [= <-].
  destruct (qualifies (proposed_root current p) p v clean funded eligible) eqn:After;
    [|reflexivity].
  apply qualification_binds_source_destination_and_policy in Before as [_ [_ [_ [_ [_ [Fresh _]]]]]].
  apply qualification_binds_source_destination_and_policy in After as [_ [Source _]].
  cbn [proposed_root live] in Source. rewrite Nat.eqb_refl in Source.
  exfalso. apply Fresh. now rewrite Source.
Qed.

(* The first carrier also requires an unchanged selecting root. The root
   identity tokens come from the owner, not the staging process. *)
Definition prepare_first_move captured_root selected_root current p v clean funded eligible :=
  if captured_root =? selected_root then prepare_selection current p v clean funded eligible
  else None.

Theorem first_move_refuses_an_intervening_root captured selected current p v clean funded eligible :
  captured <> selected ->
  prepare_first_move captured selected current p v clean funded eligible = None.
Proof.
  intro Changed. apply Nat.eqb_neq in Changed. now unfold prepare_first_move; rewrite Changed.
Qed.

(* An exact serial attempt names one transaction identity. Occupancy can
   refuse that attempt, not silently choose another set of metadata keys. *)
Definition exact_transaction (requested : nat) (vacant : nat -> bool) : option nat :=
  if vacant requested then Some requested else None.

Theorem occupied_exact_transaction_refuses requested vacant :
  vacant requested = false -> exact_transaction requested vacant = None.
Proof. intro Occupied. now unfold exact_transaction; rewrite Occupied. Qed.

Theorem exact_transaction_cannot_skip requested vacant chosen :
  exact_transaction requested vacant = Some chosen -> chosen = requested.
Proof. unfold exact_transaction. destruct (vacant requested); congruence. Qed.

(* The owner supplies exact slots from the staged readback and its live
   index. Matching logical receipts alone do not authenticate those slots. *)
Definition staged_root_may_select captured staged payload receipt live_payload live_receipt verified :=
  (captured =? staged) && (payload =? live_payload) && (receipt =? live_receipt) && verified.

Theorem staged_root_requires_attempt_and_both_slots captured staged p r live_p live_r verified :
  staged_root_may_select captured staged p r live_p live_r verified = true ->
  captured = staged /\ p = live_p /\ r = live_r /\ verified = true.
Proof. unfold staged_root_may_select. rewrite !andb_true_iff, !Nat.eqb_eq. intuition. Qed.

Print Assumptions staged_root_requires_attempt_and_both_slots.

(* Checkout covers the root and every staged metadata row in order. The
   caller still owns signed coverage of dependencies outside this batch. *)
Fixpoint staged_records_match staged live : bool :=
  match staged, live with
  | nil, nil => true
  | (key, payload, receipt) :: rest, (k, p, r) :: current =>
      (key =? k) && (payload =? p) && (receipt =? r) && staged_records_match rest current
  | _, _ => false
  end.

Theorem matching_staged_records_are_exact staged live :
  staged_records_match staged live = true -> staged = live.
Proof.
  revert live. induction staged as [|[[k p] r] rest IH];
    intros [|[[k' p'] r'] current]; cbn; try discriminate; auto.
  rewrite !andb_true_iff, !Nat.eqb_eq. intros [[[-> ->] ->] Match].
  now rewrite (IH _ Match).
Qed.

Print Assumptions matching_staged_records_are_exact.

(* The durable selector denotes a filesystem root and its reclaim queue
   together. A torn/unverified selector is not a third recovered state.
   This abstracts media verification; it is not a model of raw framing. *)
Record move_selection := MoveSelection {
  filesystem_root : nat;
  reclaim_rows : list nat;
}.

Definition with_move_debt old successor delta :=
  MoveSelection successor (reclaim_rows old ++ delta).

Definition recover_move old successor delta selector_verified :=
  if selector_verified : bool then with_move_debt old successor delta else old.

Theorem recovered_move_keeps_the_selected_root_and_queue_paired old successor delta (cut : bool) :
  if cut then
    filesystem_root (recover_move old successor delta cut) = successor /\
    (forall key, In key (reclaim_rows (recover_move old successor delta cut)) <->
      In key (reclaim_rows old) \/ In key delta)
  else recover_move old successor delta cut = old.
Proof.
  destruct cut; [|reflexivity]. split; [reflexivity |].
  intro key. unfold recover_move, with_move_debt. cbn. apply in_app_iff.
Qed.

(* Reachability is checked at service against current, retained and pinned
   roots, not merely against the move's new root. A queue row alone never
   permits retirement; the live receipt must be verified separately. *)
Definition may_retire_move_key selected key reachable exact_receipt :=
  existsb (Nat.eqb key) (reclaim_rows selected) &&
  negb reachable && exact_receipt.

Theorem move_debt_never_retires_a_reachable_or_unverified_key selected key reachable receipt :
  may_retire_move_key selected key reachable receipt = true ->
  In key (reclaim_rows selected) /\ reachable = false /\ receipt = true.
Proof.
  unfold may_retire_move_key.
  rewrite !andb_true_iff, negb_true_iff, existsb_exists.
  intros [[[k [Row Same]] Unreachable] Verified].
  apply Nat.eqb_eq in Same. subst k. now split.
Qed.

Print Assumptions recovered_move_keeps_the_selected_root_and_queue_paired.
Print Assumptions move_debt_never_retires_a_reachable_or_unverified_key.
