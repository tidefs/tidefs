(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* One recurring immutable key on two fixed members. A generation stands for
   one exact receipt, not just its number. Only authenticated observations
   enter this model. A selected omission is not a readable copy. *)
Inductive custody := Pair | LeftOmitted | RightOmitted | Gone.
Record view := View { state : custody; generation : nat; live : bool }.
Inductive action := Retire (expected : nat) (on_left : bool)
                  | Install (next : nat) (left_verified right_verified : bool)
                  | Publish (expected : nat) | Release.

(* A step is a selected boundary, not a physical write. Retire requires
   authority to remove that exact birth; a split requires its witness.
   Release assumes the last reference and pin have actually gone. *)
Definition step v a :=
  let g := generation v in
  match a with
  | Retire expected on_left =>
      if live v || negb (expected =? g) then v else
      match state v, on_left with
      | Pair, true => View LeftOmitted g false
      | Pair, false => View RightOmitted g false
      | LeftOmitted, false | RightOmitted, true => View Gone g false
      | _, _ => v
      end
  | Install next l r =>
      match state v with
      | Gone => if (g <? next) && l && r then View Pair next false else v
      | _ => v
      end
  | Publish expected =>
      match state v with
      | Pair => if expected =? g then View Pair g true else v
      | _ => v
      end
  | Release => View (state v) g false
  end.
Definition safe v := live v = true -> state v = Pair.
Definition run := fold_left step.

Lemma one_step v a : safe v -> safe (step v a) /\ generation v <= generation (step v a).
Proof.
  destruct v as [s g b], a; unfold safe; cbn [step state generation live].
  - destruct b, (expected =? g), s, on_left; cbn; intuition (try discriminate; lia).
  - destruct s; cbn [state generation live]; try solve [intuition lia].
    destruct (g <? next) eqn:E, left_verified, right_verified; cbn;
      try apply Nat.ltb_lt in E; intuition (try discriminate; lia).
  - destruct s, (expected =? g); cbn; intuition lia.
  - intuition (try discriminate; lia).
Qed.

Theorem any_cut actions v : safe v ->
  safe (run actions v) /\ generation v <= generation (run actions v).
Proof.
  revert v. induction actions as [|a rest IH]; intros v H.
  - split; [exact H|apply Nat.le_refl].
  - destruct (one_step v a H) as [S G]. destruct (IH _ S) as [T L].
    split; [exact T|exact (Nat.le_trans _ _ _ G L)].
Qed.

(* Even after the new root releases the page again, an old quoted
   retirement cannot consume its replacement. A live bit alone fails. *)
Theorem stale_retirement_never_returns old next actions side : old < next ->
  let v := run actions (View Pair next false) in step v (Retire old side) = v.
Proof.
  intro H. pose proof (proj2 (any_cut actions (View Pair next false)
    ltac:(unfold safe; discriminate))) as G.
  cbn [generation] in G. intro v.
  assert (E : (old =? generation v) = false) by (apply Nat.eqb_neq; unfold v; lia).
  cbn [step]. rewrite E, Bool.orb_true_r. reflexivity.
Qed.

Example split_blocks_publication :
  run [Retire 7 true; Publish 7; Install 8 true true; Publish 8]
      (View Pair 7 false) = View LeftOmitted 7 false.
Proof. reflexivity. Qed.
Example finish_then_recreate :
  run [Retire 7 true; Retire 7 false; Install 8 true true; Publish 8; Retire 7 false]
      (View Pair 7 false) = View Pair 8 true.
Proof. reflexivity. Qed.
Example partial_recreation_does_not_publish :
  run [Install 8 true false; Publish 8] (View Gone 7 false) = View Gone 7 false.
Proof. reflexivity. Qed.

Print Assumptions any_cut.
Print Assumptions stale_retirement_never_returns.

(* Completion of a selected split is a separate owner turn. Model the
   exact current omission and receipt checks independently from discovery.
   A geometry quote is attached to the observed frontier. Losing a quote,
   a lease or the exact peer is refusal, not ordinary write admission. *)
Definition split_peer v : option bool :=
  match state v with LeftOmitted => Some false | RightOmitted => Some true | _ => None end.

Definition may_append v :=
  match state v with LeftOmitted | RightOmitted => false | _ => true end.

Definition finish_split v expected witness unheld same_frontier funded :=
  match split_peer v with
  | Some peer =>
      if witness && unheld && same_frontier && funded
      then step v (Retire expected peer) else v
  | None => v
  end.

Theorem completion_requires_exact_authority v expected witness unheld same_frontier funded :
  finish_split v expected witness unheld same_frontier funded <> v ->
  generation v = expected /\ live v = false /\ witness = true /\ unheld = true /\
  same_frontier = true /\ funded = true /\ state (finish_split v expected witness unheld same_frontier funded) = Gone.
Proof.
  destruct v as [s g b], s, witness, unheld, same_frontier, funded;
    cbn [finish_split split_peer state] ; try (intro F; contradiction);
    destruct b; cbn [step state generation live]; try (intro F; contradiction);
    destruct (expected =? g) eqn:E; try (intro F; contradiction);
    apply Nat.eqb_eq in E; intuition.
Qed.

Theorem split_cannot_append_even_if_its_peer_is_readable g (side : bool) :
  let v := View (if side then LeftOmitted else RightOmitted) g false in
  may_append v = false /\ step v (Install (S g) true true) = v.
Proof. now destruct side. Qed.

Theorem exact_funded_peer_completes_in_either_order g (side : bool) :
  let v := View (if side then LeftOmitted else RightOmitted) g false in
  finish_split v g true true true true = View Gone g false.
Proof. destruct side; cbn [finish_split split_peer step state generation live]; now rewrite Nat.eqb_refl. Qed.

Print Assumptions completion_requires_exact_authority.
Print Assumptions split_cannot_append_even_if_its_peer_is_readable.
Print Assumptions exact_funded_peer_completes_in_either_order.

(* Candidate stop: first repair the already selected mate, with no change
   to the member inventory choice. The peer's *prepared* plan never owns
   a write; an abandoned plan is recomputed from the same semantic state.
   'fits' compares the verified successor capacity against all obligations
   in that member's ledger. The other member does not contribute space. *)
Definition recover_omission v expected repaired witness unheld fresh free_on_peer held_on_peer :=
  finish_split v expected (repaired && witness) unheld fresh (held_on_peer <=? free_on_peer).

Theorem no_peer_completion_with_short_successor v g repaired exact unheld fresh free held :
  free < held -> recover_omission v g repaired exact unheld fresh free held = v.
Proof.
  intro H. assert (held <=? free = false) as No by (apply Nat.leb_gt; lia).
  unfold recover_omission, finish_split. rewrite No.
  destruct (split_peer v); now rewrite ?Bool.andb_false_r.
Qed.

Theorem cold_selector_cut_and_lease_loser v g exact fresh free held :
  recover_omission v g false exact true fresh free held = v /\
  recover_omission v g true exact false fresh free held = v.
Proof.
  unfold recover_omission, finish_split; destruct (split_peer v);
    cbn; now rewrite ?Bool.andb_false_r.
Qed.

Theorem second_stop_is_unpublished_and_idempotent g (left : bool) free held :
  held <= free ->
  let v := View (if left then LeftOmitted else RightOmitted) g false in
  let after := recover_omission v g true true true true free held in
  after = View Gone g false /\ step after (Publish g) = after /\
  recover_omission after g true true true true free held = after.
Proof.
  intro H. cbn zeta. unfold recover_omission.
  assert (held <=? free = true) as Y by now apply Nat.leb_le.
  rewrite Y. cbn [andb].
  rewrite exact_funded_peer_completes_in_either_order. now repeat split.
Qed.

Print Assumptions no_peer_completion_with_short_successor.
Print Assumptions cold_selector_cut_and_lease_loser.
Print Assumptions second_stop_is_unpublished_and_idempotent.

(* Abandon an exact half-prepared immutable dependency, not an ordinary
   read repair. A body can be complete even if its receipt never reached
   media. The authenticated predecessor can still demand other objects
   in the same append window; only the checked typed slots are eligible.
   The observation contract stands for both the current selected graph
   (including queue indexes) and the absence of all Store/Runtime holds. *)
Inductive prepare_slots := Vacant | Body (birth : nat) | BodyReceipt (birth receipt : nat).
Record prepare_view := PrepareView {
  predecessor : nat;
  append_epoch : nat;
  left_slots : prepare_slots;
  right_slots : prepare_slots;
  reachable : bool;
  lease : bool
}.
Definition half_shape here peer :=
  match here, peer with
  | Body _, Vacant | BodyReceipt _ _, Vacant => true
  | _, _ => false
  end.
Definition same_slots x y :=
  match x, y with
  | Vacant, Vacant => true
  | Body a, Body b => a =? b
  | BodyReceipt a b, BodyReceipt c d => (a =? c) && (b =? d)
  | _, _ => false
  end.
Definition side_slots (left : bool) v := if left then left_slots v else right_slots v.

Definition abandon_half v (left : bool) root frontier observed exact available held retry :=
  let here := side_slots left v in
  let peer := side_slots (negb left) v in
  if (root =? predecessor v) && (frontier =? append_epoch v)
    && same_slots observed here && half_shape here peer && exact
    && negb (reachable v || lease v) && (held + retry <=? available)
  then PrepareView (predecessor v) (S (append_epoch v)) Vacant Vacant false false
  else v.

Theorem abandon_preserves_root_and_respects_live_authority v side root frontier seen exact available held retry :
  predecessor (abandon_half v side root frontier seen exact available held retry) = predecessor v /\
  ((reachable v = true \/ lease v = true \/ exact = false \/ available < held + retry) ->
   abandon_half v side root frontier seen exact available held retry = v).
Proof.
  unfold abandon_half. destruct (root =? predecessor v), (frontier =? append_epoch v),
    (same_slots seen (side_slots side v)), (half_shape (side_slots side v) (side_slots (negb side) v)),
    exact, (reachable v) eqn:R, (lease v) eqn:L, (held + retry <=? available) eqn:F;
    cbn; split; try reflexivity; try tauto.
  intros [K | [K | [K | K]]]; try discriminate.
  now apply Nat.leb_le in F; lia.
Qed.

Theorem old_abandon_cannot_touch_a_new_frontier v side root frontier seen exact available held retry :
  frontier <> append_epoch v -> abandon_half v side root frontier seen exact available held retry = v.
Proof.
  intros H. apply Nat.eqb_neq in H. unfold abandon_half. now rewrite H, ?Bool.andb_false_r.
Qed.

Theorem cold_retry_after_half_abandon root frontier here (left : bool) free held retry :
  half_shape here Vacant = true -> held + retry <= free ->
  let v := if left then PrepareView root frontier here Vacant false false
           else PrepareView root frontier Vacant here false false in
  let after := abandon_half v left root frontier here true free held retry in
  after = PrepareView root (S frontier) Vacant Vacant false false /\
  abandon_half after left root frontier here true free held retry = after /\
  abandon_half after left root (S frontier) here true free held retry = after.
Proof.
  intros H Fit. apply Nat.leb_le in Fit.
  assert (Fresh : forall other_epoch, abandon_half
       (PrepareView root (S frontier) Vacant Vacant false false)
       left root other_epoch here true free held retry =
       PrepareView root (S frontier) Vacant Vacant false false).
  { intro other_epoch. unfold abandon_half. destruct left;
      cbn [side_slots negb half_shape left_slots right_slots]; now rewrite ?Bool.andb_false_r. }
  assert (First : abandon_half
       (if left then PrepareView root frontier here Vacant false false
        else PrepareView root frontier Vacant here false false)
       left root frontier here true free held retry =
       PrepareView root (S frontier) Vacant Vacant false false).
  { destruct here as [|birth|birth receipt]; cbn in H; try discriminate;
      destruct left; unfold abandon_half;
      cbn [side_slots negb half_shape left_slots right_slots predecessor append_epoch reachable lease same_slots];
      now rewrite !Nat.eqb_refl, Fit. }
  cbn zeta. rewrite First. repeat split; apply Fresh.
Qed.

Theorem matched_pair_cannot_be_abandoned root frontier birth other receipt peer_receipt reachable lease side seen exact free held retry :
  let v := PrepareView root frontier (BodyReceipt birth receipt) (BodyReceipt other peer_receipt) reachable lease in
  abandon_half v side root frontier seen exact free held retry = v.
Proof. cbn zeta; unfold abandon_half; destruct side; cbn [side_slots left_slots right_slots negb half_shape]; now rewrite ?Bool.andb_false_r. Qed.

Print Assumptions abandon_preserves_root_and_respects_live_authority.
Print Assumptions old_abandon_cannot_touch_a_new_frontier.
Print Assumptions cold_retry_after_half_abandon.
Print Assumptions matched_pair_cannot_be_abandoned.

(* The selected root commits graph membership, not every record below its
   member sequence frontier. Another publisher can advance that frontier
   without referencing these slots or moving the active append window.
   Genesis is an append window too; its identity is zero. The recovery
   caller must authenticate current window membership, type and exact
   bytes, and must reject reachability through any current root or hold.
   An optional receipt must authenticate the same bytes and current
   member roster; its generation need not follow the current root's.
   A successful replay first rechecks the physical observation, then
   writes a successor inventory and funds the ordinary mirrored retry. *)
Definition advance_unrelated_root v :=
  PrepareView (S (predecessor v)) (append_epoch v) (left_slots v)
    (right_slots v) (reachable v) (lease v).

Definition recover_typed_prepare v side root window slots exact_type exact_bytes
    active_slots valid_receipt available held retry :=
  abandon_half v side root window slots
    (exact_type && exact_bytes && active_slots && valid_receipt) available held retry.

Theorem newer_unrelated_root_blocks_a_stale_quote v side window slots typ bytes active receipt free held retry :
  recover_typed_prepare (advance_unrelated_root v) side (predecessor v) window slots
    typ bytes active receipt free held retry = advance_unrelated_root v.
Proof.
  unfold recover_typed_prepare, abandon_half, advance_unrelated_root.
  cbn [predecessor].
  replace (predecessor v =? S (predecessor v)) with false by
    (symmetry; apply Nat.eqb_neq; lia).
  reflexivity.
Qed.

Theorem rechecked_half_can_retry_after_unrelated_root_advance root window here (side : bool)
    birth selected_next receipt_gen canonical_gen free held retry :
  (here = Body birth \/ here = BodyReceipt birth receipt_gen) ->
  birth < selected_next -> receipt_gen < canonical_gen -> held + retry <= free ->
  let old := if side then PrepareView root window here Vacant false false
             else PrepareView root window Vacant here false false in
  let now := advance_unrelated_root old in
  recover_typed_prepare now side (S root) window here true true true true free held retry
    = PrepareView (S root) (S window) Vacant Vacant false false.
Proof.
  intros [-> | ->] _ _ Fit; apply Nat.leb_le in Fit;
    destruct side; unfold recover_typed_prepare, advance_unrelated_root, abandon_half;
    cbn [side_slots negb half_shape left_slots right_slots predecessor append_epoch reachable lease same_slots andb];
    now rewrite !Nat.eqb_refl, Fit.
Qed.

Theorem rechecked_recovery_refuses_live_or_inexact_slots v side root window slots typ bytes active receipt free held retry :
  reachable v = true \/ lease v = true \/ typ = false \/ bytes = false \/ active = false \/
  receipt = false \/ free < held + retry ->
  recover_typed_prepare v side root window slots typ bytes active receipt free held retry = v.
Proof.
  intro H. unfold recover_typed_prepare.
  apply (proj2 (abandon_preserves_root_and_respects_live_authority
     v side root window slots _ free held retry)).
  destruct H as [H | [H | [H | [H | [H | [H | H]]]]]].
  - now left.
  - now right; left.
  - right; right; left. now rewrite H.
  - right; right; left. now rewrite H, ?Bool.andb_false_r.
  - right; right; left. now rewrite H, ?Bool.andb_false_r.
  - right; right; left. now rewrite H, ?Bool.andb_false_r.
  - now right; right; right.
Qed.

Print Assumptions newer_unrelated_root_blocks_a_stale_quote.
Print Assumptions rechecked_half_can_retry_after_unrelated_root_advance.
Print Assumptions rechecked_recovery_refuses_live_or_inexact_slots.

(* A retired typed dependency can recur at the same key. Physical slots on
   one member do not establish which lifetime a historical reference is
   nominating. A matched omission completes the old retirement; it cannot
   be reused as authority for the unmatched pair. The latter requires an
   exact typed digest, current append locations, the checked peer vacancy,
   and the current semantic graph and hold checks. Refusal and deferral
   do not advance the old nomination or return any file queue credit. *)
Inductive named_pick := OrdinaryPair | OmitOld | AbandonPrepare | HoldNamed | RejectNamed.
Definition choose_named (one_side old_witness typed exact_append recent live_or_held : bool) :=
  if live_or_held then HoldNamed else
  if negb one_side then OrdinaryPair else
  if old_witness then OmitOld else
  if typed && exact_append && recent then AbandonPrepare else RejectNamed.

Theorem unpaired_named_abandonment_requires_independent_evidence half old typed exact recent held :
  choose_named half old typed exact recent held = AbandonPrepare ->
  half = true /\ old = false /\ typed = true /\ exact = true /\ recent = true /\ held = false.
Proof. destruct half, old, typed, exact, recent, held; simpl; intuition discriminate. Qed.

Theorem old_omission_never_authorizes_discard_of_new_append typed exact recent :
  choose_named true true typed exact recent false = OmitOld.
Proof. reflexivity. Qed.

Definition checkpoint_selected choice verified payable :=
  match choice with
  | OrdinaryPair | OmitOld | AbandonPrepare => verified && payable
  | HoldNamed | RejectNamed => false
  end.
Definition named_file_credit choice verified payable :=
  match choice with AbandonPrepare => false | _ => checkpoint_selected choice verified payable end.

Theorem abandoned_prepare_needs_funded_verified_checkpoint verified payable :
  checkpoint_selected AbandonPrepare verified payable = true ->
  verified = true /\ payable = true /\ named_file_credit AbandonPrepare verified payable = false.
Proof. simpl. now rewrite andb_true_iff. Qed.

Theorem cut_before_prepared_inventory_selection_preserves_root v side root window slots t b a g free hold retry :
  let after := recover_typed_prepare v side root window slots t b a g free hold retry in
  predecessor after = predecessor v /\
  (reachable v = true -> after = v).
Proof.
  cbn zeta. unfold recover_typed_prepare.
  destruct (abandon_preserves_root_and_respects_live_authority
    v side root window slots (t && b && a && g) free hold retry) as [R Keep].
  split; [exact R | intro Live; apply Keep; now left].
Qed.

Print Assumptions unpaired_named_abandonment_requires_independent_evidence.
Print Assumptions old_omission_never_authorizes_discard_of_new_append.
Print Assumptions abandoned_prepare_needs_funded_verified_checkpoint.
Print Assumptions cut_before_prepared_inventory_selection_preserves_root.

(* Inventory framing and alignment consume free staging. Preserve funded
   commitments on the successor, not every unclaimed byte in the old tail.
   This is physical release only, not a quote for a subsequent write. *)
Definition funded_abandonment choice verified successor committed :=
  checkpoint_selected choice verified (committed <=? successor).

Theorem unclaimed_tail_can_shrink_during_verified_abandonment prior successor committed :
  committed <= successor -> successor < prior ->
  funded_abandonment AbandonPrepare true successor committed = true /\
  named_file_credit AbandonPrepare true true = false.
Proof. intros Floor _. apply Nat.leb_le in Floor. split; [exact Floor | reflexivity]. Qed.

Theorem unpayable_abandonment_selects_nothing choice verified successor committed :
  successor < committed -> funded_abandonment choice verified successor committed = false.
Proof.
  intro H. apply Nat.leb_gt in H. unfold funded_abandonment. rewrite H.
  destruct choice, verified; reflexivity.
Qed.

Print Assumptions unclaimed_tail_can_shrink_during_verified_abandonment.
Print Assumptions unpayable_abandonment_selects_nothing.
