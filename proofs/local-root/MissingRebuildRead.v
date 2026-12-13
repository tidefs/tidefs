(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool Arith Lia.

(* Inputs to the mounted chunk reader. The strict current receipt read has
   checked the attached target's copy, length and digest. In the mismatch
   path, Pool separately checks durable lifecycle and historical receipts;
   the filesystem still checks the expected chunk checksum and identity. *)
Record ReadEvidence := {
  exact_missing_rebuild : bool;
  successor_matches_candidate : bool;
  exact_predecessor_receipt : bool;
  same_receipted_payload : bool;
  strict_current_read : bool;
  chunk_matches_manifest : bool
}.

Definition accept (expected observed : nat) (e : ReadEvidence) : bool :=
  negb (expected =? 0) && strict_current_read e && chunk_matches_manifest e &&
  ((expected =? observed) ||
    ((expected <? observed) && exact_missing_rebuild e &&
      successor_matches_candidate e && exact_predecessor_receipt e &&
      same_receipted_payload e)).

Theorem no_read_without_strict_authority_and_manifest : forall expected observed e,
  accept expected observed e = true ->
  expected <> 0 /\ strict_current_read e = true /\ chunk_matches_manifest e = true.
Proof.
  intros expected observed e H. unfold accept in H.
  repeat rewrite andb_true_iff in H. destruct H as [[[Hnz Hread] Hchunk] _].
  apply negb_true_iff, Nat.eqb_neq in Hnz. auto.
Qed.

Theorem ordinary_read_requires_exact_generation : forall expected observed e,
  exact_missing_rebuild e = false ->
  accept expected observed e = true -> expected = observed.
Proof.
  intros expected observed e Hmode H. unfold accept in H.
  rewrite Hmode in H. repeat rewrite andb_false_r in H. rewrite orb_false_r in H.
  repeat rewrite andb_true_iff in H. destruct H as [[[ _ _] _] Hsame]. now apply Nat.eqb_eq.
Qed.

Theorem advanced_generation_requires_the_exact_same_payload_transition :
  forall expected observed e, expected <> observed -> accept expected observed e = true ->
  expected < observed /\ exact_missing_rebuild e = true /\
  successor_matches_candidate e = true /\ exact_predecessor_receipt e = true /\
  same_receipted_payload e = true.
Proof.
  intros expected observed e Hneq H. unfold accept in H.
  apply Nat.eqb_neq in Hneq. rewrite Hneq, orb_false_l in H.
  repeat rewrite andb_true_iff in H.
  destruct H as [_ [[[[Hnew Hmode] Hcandidate] Hreceipt] Hbytes]].
  apply Nat.ltb_lt in Hnew. auto.
Qed.

Theorem verified_rebuild_prefix_can_serve_the_manifest : forall expected observed,
  0 < expected < observed ->
  accept expected observed
    {| exact_missing_rebuild := true; successor_matches_candidate := true;
       exact_predecessor_receipt := true; same_receipted_payload := true;
       strict_current_read := true; chunk_matches_manifest := true |} = true.
Proof.
  intros expected observed [Hnonzero Hnew]. unfold accept; simpl.
  assert (Hnz : (expected =? 0) = false) by (apply Nat.eqb_neq; lia).
  apply Nat.ltb_lt in Hnew. rewrite Hnz, Hnew. simpl. now rewrite orb_true_r.
Qed.

Print Assumptions no_read_without_strict_authority_and_manifest.
Print Assumptions ordinary_read_requires_exact_generation.
Print Assumptions advanced_generation_requires_the_exact_same_payload_transition.
Print Assumptions verified_rebuild_prefix_can_serve_the_manifest.

(* The recovery-only owner retains the authenticated source allocation. A
   prepared candidate alone is not a new selection; only an exact, durable
   candidate and a committed pair of receipts can select the new roster. *)
Inductive CopyStage := SourceOnly | CandidateSynced | PairSelected.
Definition prepare_copy (s : CopyStage) (source_exact candidate_synced : bool) :=
  match s with
  | SourceOnly => if source_exact && candidate_synced then CandidateSynced else SourceOnly
  | _ => s
  end.
Definition select_copy (s : CopyStage) (receipts_committed : bool) :=
  match s with
  | CandidateSynced => if receipts_committed then PairSelected else CandidateSynced
  | _ => s
  end.
Theorem retaining_source_selects_only_a_verified_durable_pair : forall a b c,
  select_copy (prepare_copy SourceOnly a b) c = PairSelected <->
    a = true /\ b = true /\ c = true.
Proof. intros [] [] []; simpl; intuition discriminate. Qed.
Print Assumptions retaining_source_selects_only_a_verified_durable_pair.

(* A root shadowed by a newer unselected append may be copied only from
   the exact predecessor of the selected receipt, not from the new append.
   Authentication of the selected receipt and payload is an input. *)
Definition hidden_source old_receipt latest_root physical_root exact : bool :=
  (old_receipt <? latest_root) && (S physical_root =? old_receipt) && exact.

Theorem hidden_source_rejects_the_unselected_birth : forall receipt latest from exact,
  hidden_source receipt latest from exact = true -> from < receipt < latest /\ exact = true.
Proof.
  intros receipt latest from exact H. unfold hidden_source in H.
  repeat rewrite andb_true_iff in H. destruct H as [[Hlt Hborn] Hexact].
  apply Nat.ltb_lt in Hlt. apply Nat.eqb_eq in Hborn.
  split; [lia | exact Hexact].
Qed.

Theorem restored_source_must_be_synced_before_receipts : forall a b c d,
  select_copy (prepare_copy SourceOnly (a && b) c) d = PairSelected <->
    a = true /\ b = true /\ c = true /\ d = true.
Proof. intros [] [] [] []; simpl; intuition discriminate. Qed.

Print Assumptions hidden_source_rejects_the_unselected_birth.
Print Assumptions restored_source_must_be_synced_before_receipts.

(* The selected physical frame, parent and clear-versus-virgin distinction
   come from raw Store authority. The successor is already tied to the
   active replacement epoch, roster and exact earlier payload digest. *)
Module SplitRootReceipt.
Inductive Choice := Virgin | Old | ExtendsOld | FirstOnCandidate | Other.
Inductive Write := NoWrite | ToSurvivor | ToCandidate.

Definition finish source candidate exact_roster exact_roots :=
  if exact_roster && exact_roots then
    match source, candidate with
    | ExtendsOld, Virgin => ToCandidate
    | Old, FirstOnCandidate => ToSurvivor
    | _, _ => NoWrite
    end
  else NoWrite.

Theorem repairs_only_the_lagging_exact_copy : forall s c r p,
  (finish s c r p = ToCandidate <->
    s = ExtendsOld /\ c = Virgin /\ r = true /\ p = true) /\
  (finish s c r p = ToSurvivor <->
    s = Old /\ c = FirstOnCandidate /\ r = true /\ p = true).
Proof. intros [] [] [] []; simpl; intuition discriminate. Qed.

Theorem no_new_selection_from_two_unselected_copies : forall r p,
  finish Old Virgin r p = NoWrite.
Proof. intros [] []; reflexivity. Qed.

Print Assumptions repairs_only_the_lagging_exact_copy.
Print Assumptions no_new_selection_from_two_unselected_copies.
End SplitRootReceipt.



(* Completion is historical status, not an active handoff. A writer may use
   the normal full-pair checkpoint only on the committed successor roster. *)
Definition completed_roster (complete stable successor fenced : bool) :=
  complete && stable && successor && negb fenced.
Theorem incomplete_rosters_do_not_checkpoint : forall c s r f,
  completed_roster c s r f = true <-> c = true /\ s = true /\ r = true /\ f = false.
Proof. intros [] [] [] []; simpl; intuition discriminate. Qed.
Print Assumptions incomplete_rosters_do_not_checkpoint.

(* Only the surviving member can nominate a root from the immediately
   preceding pair. The selected, strictly verified root names candidates;
   a nomination cannot make an object outside that history reclaimable or
   release anything still reachable in the live or pinned graph. *)
Definition historical_nomination (complete survivor prior_pair selected verified : bool) :=
  complete && survivor && prior_pair && selected && verified.
Definition may_retire_from_predecessor (nomination named protected : bool) :=
  nomination && named && negb protected.
Theorem predecessor_nomination_never_overrides_protection : forall c s p a v n r,
  may_retire_from_predecessor (historical_nomination c s p a v) n r = true <->
    c = true /\ s = true /\ p = true /\ a = true /\ v = true /\ n = true /\ r = false.
Proof. intros [] [] [] [] [] [] []; simpl; intuition discriminate. Qed.
Print Assumptions predecessor_nomination_never_overrides_protection.

(* The normal immutable omission requires at most one birth per slot. The
   completed rebuild leaves one additional receipt, not another payload. The
   checker supplies strict frame/replay, both rosters and equal payload; the
   owner supplies an unreachable name with no protected birth. The inventory
   may erase precisely these births, not arbitrary history under their keys. *)
From Coq Require Import List.
Import ListNotations.
Definition retained_source_inventory (payload receipts : list nat)
    (current_body current_copy : nat) (verified free : bool) :=
  match payload, receipts with
  | [b], [p; s] => verified && free && (b =? current_body) && (s =? current_copy)
                    && (b <? p) && (p <? s)
  | _, _ => false
  end.
Theorem retained_source_omits_only_the_checked_births : forall bodies copies b s v free,
  retained_source_inventory bodies copies b s v free = true ->
  exists p, bodies = [b] /\ copies = [p;s] /\ b < p < s /\ v = true /\ free = true.
Proof.
  intros bodies copies b s v free.
  destruct bodies as [|body [|? ?]], copies as [|old [|cur [|? ?]]]; simpl; try discriminate.
  repeat rewrite andb_true_iff. intros [[[[[V F] B] S] L] R].
  apply Nat.eqb_eq in B, S; apply Nat.ltb_lt in L, R. subst. exists old; auto.
Qed.
Print Assumptions retained_source_omits_only_the_checked_births.

(* A selected hold on either member excludes the subject from both plans.
   If one copy is already absent, its selected inventory must authenticate
   the missing receipt before the other member may omit its copy. *)
Definition mirror_release (held_left held_right peer_present omission_verified : bool) :=
  negb (held_left || held_right) && (peer_present || omission_verified).
Theorem mirror_release_requires_both_free l r p v :
  mirror_release l r p v = true <-> l = false /\ r = false /\ (p = true \/ v = true).
Proof. destruct l,r,p,v; simpl; intuition discriminate. Qed.
Print Assumptions mirror_release_requires_both_free.

(* A deferred file nomination is not evidence that the file queue can be
   acknowledged. A deferred named nomination also retains its entire ancestry:
   one unproved name vetoes a plan even when all other names were checked. *)
Inductive checkpoint_observation := LiveChecked | PriorRetirement | DeferredHistory.
Definition handles_name o := match o with DeferredHistory => false | _ => true end.
Definition completes_file o left right :=
  match o with LiveChecked => left && right | _ => false end.
Theorem deferred_name_vetoes_plan observations :
  In DeferredHistory observations -> forallb handles_name observations = false.
Proof. induction observations as [|x xs IH]; simpl; [tauto|]. intros [H|H];
  [subst; reflexivity|rewrite (IH H), andb_false_r; reflexivity]. Qed.
Theorem completed_file_requires_both_inventories o l r : completes_file o l r = true ->
  o = LiveChecked /\ l = true /\ r = true.
Proof. destruct o,l,r; simpl; intuition discriminate. Qed.
Print Assumptions deferred_name_vetoes_plan.
Print Assumptions completed_file_requires_both_inventories.

(* Quiet, busy and refused members all lack a ready inventory. If both
   still have a named object, plan both omissions before either write.
   A cut between selectors still needs the durable omission witness. *)
Definition admit_named_quotes (shared ready_left ready_right : bool) :=
  negb shared || (ready_left && ready_right).
Theorem refused_peer_preserves_shared_name l r :
  l = false \/ r = false -> admit_named_quotes true l r = false.
Proof. destruct l,r; simpl; intuition discriminate. Qed.
Theorem prior_split_does_not_veto_peer l r :
  admit_named_quotes false l r = true.
Proof. reflexivity. Qed.
Theorem shared_name_requires_ready_pair l r :
  admit_named_quotes true l r = true <-> l = true /\ r = true.
Proof. apply andb_true_iff. Qed.
Print Assumptions refused_peer_preserves_shared_name.
Print Assumptions prior_split_does_not_veto_peer.
Print Assumptions shared_name_requires_ready_pair.
