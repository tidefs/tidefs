(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia List.
Import ListNotations.

(* Member numbers name exact incarnations in one ordered topology. The
   model assumes receipt and payload validation before decode. It does not
   infer access to the selected root or a decision from these rows. *)
Record target := Target { shard_index : nat; member : nat }.
Definition loss := nat -> bool.
Definition by_members (members : list nat) : loss :=
  fun m => if in_dec Nat.eq_dec m members then true else false.
Definition union_loss (a b : loss) : loss := fun m => a m || b m.

Definition retained (lost : loss) (stripe : list target) :=
  filter (fun t => negb (lost (member t))) stripe.

Definition survivor_indices (lost : loss) (stripe : list target) :=
  nodup Nat.eq_dec (map shard_index (retained lost stripe)).

Definition recoverable k lost stripe := k <=? length (survivor_indices lost stripe).

Theorem surviving_indices_do_not_count_duplicates lost stripe :
  NoDup (survivor_indices lost stripe).
Proof. apply NoDup_nodup. Qed.

Theorem union_counts_each_retained_target_once a b stripe :
  retained (union_loss a b) stripe = retained a (retained b stripe).
Proof.
  unfold retained, union_loss. induction stripe as [|t ts IH]; [reflexivity|].
  simpl. destruct (a (member t)) eqn:A, (b (member t)); simpl;
    try rewrite A; simpl; now rewrite IH.
Qed.

(* Coverage is checked only on member rows of this stripe. Do not use
   this reduction for quorum, route, or other serving predicates. *)
Definition covers_on stripe (required checked : loss) :=
  forallb (fun t => negb (required (member t)) || checked (member t)) stripe.

Theorem larger_loss_covers_subsets_for_shard_count small large stripe k :
  covers_on stripe small large = true ->
  recoverable k large stripe = true -> recoverable k small stripe = true.
Proof.
  unfold recoverable. rewrite !Nat.leb_le. intros Contains Sufficient.
  enough (length (survivor_indices large stripe) <= length (survivor_indices small stripe)) by lia.
  apply NoDup_incl_length; [apply surviving_indices_do_not_count_duplicates|].
  unfold incl, survivor_indices. intros i H.
  apply nodup_In in H. apply nodup_In.
  apply in_map_iff in H as [t [Eq Remains]]. apply in_map_iff.
  exists t. split; [exact Eq|].
  unfold retained in *. apply filter_In in Remains as [Listed Live].
  apply filter_In. split; [exact Listed|].
  apply forallb_forall with (x := t) in Contains; [|exact Listed].
  destruct (small (member t)), (large (member t)); simpl in *; congruence.
Qed.

Definition can_serve (current_authority : bool) k lost stripe :=
  current_authority && recoverable k lost stripe.

(* Cover evidence is built from authenticated policy and topology, not
   inferred from the passing cases. A discarded scenario still needs a
   known containing mask among the cases that will actually be checked. *)
Definition covers_losses stripe (required compiled : list loss) :=
  forallb (fun small => existsb (covers_on stripe small) compiled) required.

Theorem compiled_losses_cover_every_required_scenario required compiled stripe k :
  covers_losses stripe required compiled = true ->
  forallb (fun lost => recoverable k lost stripe) compiled = true ->
  forallb (fun lost => recoverable k lost stripe) required = true.
Proof.
  intros Ref Pass. apply forallb_forall. intros small Needed.
  unfold covers_losses in Ref.
  apply forallb_forall with (x := small) in Ref; [|exact Needed].
  apply existsb_exists in Ref as [large [Listed Contains]].
  apply larger_loss_covers_subsets_for_shard_count with large; [exact Contains|].
  now apply forallb_forall with (x := large) in Pass.
Qed.

Theorem reconstructable_never_substitutes_for_serving_authority k lost stripe :
  can_serve false k lost stripe = false.
Proof. reflexivity. Qed.

(* In this single-stripe model the version token binds the exact
   topology, policy and verified stripe assignment. No claim may be
   cached across a change to any of them. The work bound counts the
   input cases and rows, not their product or runtime duration. *)
Definition qualifies (expected observed max_cases max_rows k : nat)
    (required compiled : list loss) (stripe : list target) :=
  (expected =? observed) && (0 <? k) &&
  (0 <? length required) && (length required <=? max_cases) &&
  (0 <? length compiled) && (length compiled <=? max_cases) &&
  (length stripe <=? max_rows) && covers_losses stripe required compiled &&
  forallb (fun lost => recoverable k lost stripe) compiled.

Theorem qualification_checks_revision_limits_and_every_required_loss
    expected observed max_cases max_rows k required compiled stripe :
  qualifies expected observed max_cases max_rows k required compiled stripe = true ->
  expected = observed /\ 0 < k /\ 0 < length required /\ length required <= max_cases /\
  0 < length compiled /\ length compiled <= max_cases /\ length stripe <= max_rows /\
  forallb (fun lost => recoverable k lost stripe) required = true.
Proof.
  unfold qualifies. repeat rewrite andb_true_iff.
  rewrite Nat.eqb_eq, !Nat.ltb_lt, !Nat.leb_le.
  intros [[[[[[[[Same Positive] Required] RequiredLimit] Checked] CheckedLimit]
    RowLimit] Coverage] Pass].
  repeat split; auto. now apply compiled_losses_cover_every_required_scenario with compiled.
Qed.

Definition four_plus_two := [Target 0 0; Target 1 1; Target 2 2;
                             Target 3 3; Target 4 4; Target 5 5].

Example each_rack_fits_but_the_cross_rack_feed_does_not :
  forallb (fun rack => recoverable 4 (by_members rack) four_plus_two)
    [[0;1]; [2;3]; [4;5]] = true /\
  recoverable 4 (by_members [1;3;5]) four_plus_two = false.
Proof. split; reflexivity. Qed.

Example overlapping_causes_count_the_member_once :
  recoverable 4 (union_loss (by_members [0;1]) (by_members [1])) four_plus_two = true /\
  recoverable 4 (union_loss (by_members [0;1]) (by_members [4])) four_plus_two = false.
Proof. split; reflexivity. Qed.

Example two_copies_of_one_index_are_not_two_decoding_inputs :
  recoverable 2 (by_members []) [Target 0 0; Target 0 1] = false.
Proof. reflexivity. Qed.

Example stale_revision_or_insufficient_budget_refuses :
  let rack := [by_members [0;1]] in
  qualifies 1 2 1 6 4 rack rack four_plus_two = false /\
  qualifies 1 1 1 5 4 rack rack four_plus_two = false /\
  qualifies 1 1 1 6 4 rack rack four_plus_two = true.
Proof. repeat split; reflexivity. Qed.

Example omitting_a_cross_rack_feed_cannot_pass_coverage :
  let racks := map by_members [[0;1]; [2;3]; [4;5]] in
  qualifies 1 1 4 6 4 (by_members [1;3;5] :: racks) racks four_plus_two = false /\
  qualifies 1 1 4 6 4 racks racks four_plus_two = true.
Proof. split; reflexivity. Qed.

Example one_checked_loss_can_cover_a_smaller_required_loss :
  qualifies 1 1 2 6 4 [by_members [0]; by_members [0;1]]
    [by_members [0;1]] four_plus_two = true.
Proof. reflexivity. Qed.
