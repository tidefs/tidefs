(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia List.

(* The models identify exact authenticated objects by abstract names. A
   decoder's guarantee that unequal tuples cannot share a valid name, and
   the media barriers that produce the copy patterns, are external. *)
Record Bound := {
  dataset : nat;
  root : nat;
  span : nat;
  stop : nat;
  head : nat
}.
Definition bound_eq (x y : Bound) : {x = y} + {x <> y}.
Proof. decide equality; apply Nat.eq_dec. Defined.

Record Choice := { serial : nat; receipt : nat; pending : option Bound }.
Definition choice_eq (x y : Choice) : {x = y} + {x <> y}.
Proof.
  decide equality; try apply Nat.eq_dec.
  decide equality; apply bound_eq.
Defined.

Definition select_normals (a b : option Choice) : option Choice :=
  match a, b with
  | None, x | x, None => x
  | Some x, Some y =>
      if choice_eq x y then Some x
      else if S (serial x) =? serial y then Some y
      else if S (serial y) =? serial x then Some x else None
  end.

Definition select (a b witness : option Choice) : option Choice :=
  match a, b with
  | None, None => witness
  | _, _ =>
      match select_normals a b, witness with
      | Some x, Some w =>
          if serial x =? serial w then
            if choice_eq x w then Some x else None
          else if (S (serial x) =? serial w) || (S (serial w) =? serial x)
               then Some x else None
      | found, None => found
      | None, Some _ => None
      end
  end.

Definition intent_after (old : Choice) (next : Bound) : Choice :=
  {| serial := S (serial old); receipt := receipt old; pending := Some next |}.

Theorem prepare_does_not_replace_agreeing_normals old b :
  select (Some old) (Some old) (Some (intent_after old b)) = Some old.
Proof.
  simpl. destruct (choice_eq old old); [|contradiction].
  simpl. rewrite (proj2 (Nat.eqb_neq _ _) (Nat.neq_succ_diag_r (serial old))).
  now rewrite Nat.eqb_refl.
Qed.

Theorem acknowledged_bound_survives_one_lost_copy chosen :
  select None (Some chosen) (Some chosen) = Some chosen /\
  select (Some chosen) None (Some chosen) = Some chosen /\
  select (Some chosen) (Some chosen) None = Some chosen.
Proof.
  simpl. rewrite Nat.eqb_refl. destruct (choice_eq chosen chosen); auto.
  contradiction.
Qed.

Theorem agreeing_receipts_do_not_override_inconsistent_same_serial old alien :
  serial old = serial alien -> old <> alien ->
  select (Some old) (Some old) (Some alien) = None.
Proof.
  intros S H. simpl. destruct (choice_eq old old); [|contradiction].
  now rewrite S, Nat.eqb_refl; destruct (choice_eq old alien).
Qed.

Inductive View := Refuse | RootOnly | Replay (name : nat).
(* checked_end is the end of the contiguous validated raw prefix in the
   selected span. The independently checked head identity includes its
   digest and exact lifetime, not just the logical intent counter. *)
Definition recover (selected : option Choice) (actual_dataset actual_root actual_span checked_end : nat)
    (validated_head : option nat) : View :=
  match selected with
  | None => Refuse
  | Some c => match pending c with
    | None => RootOnly
    | Some b => match validated_head with
      | None => Refuse
      | Some h => if (dataset b =? actual_dataset) && (root b =? actual_root)
                    && (span b =? actual_span) && (stop b <=? checked_end)
                    && (head b =? h) then Replay h else Refuse
      end
    end
  end.

Theorem checked_end_must_cover_chosen_head old b d r s seen h :
  seen < stop b -> recover (Some (intent_after old b)) d r s seen h = Refuse.
Proof.
  intros H. destruct h as [h|]; simpl; auto.
  apply Nat.leb_gt in H. now rewrite H, !andb_false_r.
Qed.

Theorem newer_raw_head_cannot_shadow_exact_choice old b seen h :
  head b <> h ->
  recover (Some (intent_after old b)) (dataset b) (root b) (span b) seen (Some h) = Refuse.
Proof. intros H. simpl. rewrite (proj2 (Nat.eqb_neq _ _) H). now rewrite andb_false_r. Qed.

Theorem verified_prefix_does_not_depend_on_suffix old b seen :
  stop b <= seen ->
  recover (Some (intent_after old b)) (dataset b) (root b) (span b) seen (Some (head b)) = Replay (head b).
Proof. intros H. simpl. apply Nat.leb_le in H. now rewrite H, !Nat.eqb_refl. Qed.

Theorem absent_selector_is_not_an_empty_inventory d r s cursor h :
  recover None d r s cursor h = Refuse.
Proof. reflexivity. Qed.

Definition root_after (old : Choice) (new_receipt : nat) (coverage : option Bound) : Choice :=
  {| serial := S (serial old); receipt := new_receipt;
     pending := match pending old, coverage with
       | Some held, Some exact => if bound_eq held exact then None else Some held
       | held, _ => held
       end |}.

Theorem unrelated_root_selection_preserves_pending old b new_receipt :
  pending old = Some b -> pending (root_after old new_receipt None) = Some b.
Proof. simpl. now intros ->. Qed.

Theorem coverage_must_match_exact_pending_head old b wrong new_receipt :
  pending old = Some b -> b <> wrong ->
  pending (root_after old new_receipt (Some wrong)) = Some b.
Proof. simpl. intros -> H. destruct (bound_eq b wrong); congruence. Qed.

Theorem only_exact_coverage_clears_held_bound old b new_receipt :
  pending old = Some b -> pending (root_after old new_receipt (Some b)) = None.
Proof. simpl. intros ->. destruct (bound_eq b b); congruence. Qed.

(* The filesystem decodes and authenticates a covering root before it
   supplies its exact bound. This models only the later selector step;
   a normal root publication never consumes that obligation. *)
Definition clear_after (old : Choice) (covered : Bound) : option Choice :=
  match pending old with
  | Some held => if bound_eq held covered then
      Some {| serial := S (serial old); receipt := receipt old; pending := None |}
      else None
  | None => None
  end.

Theorem same_receipt_clear_needs_exact_coverage old b wrong :
  pending old = Some b -> b <> wrong -> clear_after old wrong = None.
Proof. unfold clear_after; intros -> H; destruct (bound_eq b wrong); congruence. Qed.

Theorem prepared_clear_preserves_old_bound old covered cleared :
  clear_after old covered = Some cleared ->
  select (Some old) (Some old) (Some cleared) = Some old.
Proof.
  unfold clear_after. destruct (pending old) as [b|]; [|discriminate].
  destruct (bound_eq b covered); [|discriminate].
  intros H; inversion H; subst cleared; simpl.
  destruct (choice_eq old old); [|contradiction].
  simpl. rewrite (proj2 (Nat.eqb_neq _ _) (Nat.neq_succ_diag_r (serial old))).
  now rewrite Nat.eqb_refl.
Qed.

Theorem acknowledged_clear_keeps_receipt_and_suppresses_raw_replay old covered cleared d r s seen h :
  clear_after old covered = Some cleared ->
  receipt cleared = receipt old /\
  recover (Some cleared) d r s seen h = RootOnly.
Proof.
  unfold clear_after. destruct (pending old) as [b|]; [|discriminate].
  destruct (bound_eq b covered); [|discriminate].
  intros H; inversion H; subst cleared; simpl; auto.
Qed.

(* Bytes and record slots are separate resources. One selected successor
   must leave enough in both for its fold and its cleanup; an append that
   is not that fold may spend only surplus. No inventory rotation supplies
   credit while a bound still names its predecessor span. *)
Record Credit := { bytes : nat; records : nat }.
Definition plus_credit (a b : Credit) :=
  {| bytes := bytes a + bytes b; records := records a + records b |}.
Definition spend (want free : Credit) : option Credit :=
  if (bytes want <=? bytes free) && (records want <=? records free) then
    Some {| bytes := bytes free - bytes want;
            records := records free - records want |}
  else None.
Definition admit (append fold cleanup available : Credit) : option Credit :=
  match spend (plus_credit fold cleanup) available with
  | Some surplus => match spend append surplus with
                    | Some _ => spend append available
                    | None => None end
  | None => None
  end.

Lemma spend_exact wanted free left :
  spend wanted free = Some left -> plus_credit wanted left = free.
Proof.
  destruct wanted as [wb wr], free as [fb fr]; unfold spend, plus_credit; simpl.
  destruct ((wb <=? fb) && (wr <=? fr)) eqn:H; [|discriminate].
  intros E; inversion E; subst left; simpl.
  apply andb_true_iff in H as [Hb Hr].
  apply Nat.leb_le in Hb, Hr.
  now rewrite (Nat.add_sub_assoc _ _ _ Hb), (Nat.add_sub_assoc _ _ _ Hr),
              (Nat.add_comm wb fb), (Nat.add_comm wr fr), !Nat.add_sub.
Qed.

Theorem admitted_append_leaves_fold_and_cleanup append fold cleanup available left :
  admit append fold cleanup available = Some left ->
  exists after_fold end_credit,
    spend fold left = Some after_fold /\ spend cleanup after_fold = Some end_credit.
Proof.
  unfold admit.
  destruct (spend (plus_credit fold cleanup) available) as [surplus|] eqn:H; [|discriminate].
  destruct (spend append surplus) as [excess|] eqn:Hsurplus; [|discriminate].
  intros Hleft.
  apply spend_exact in H, Hsurplus, Hleft.
  subst surplus available.
  destruct append as [ab ar], fold as [fb fr], cleanup as [cb cr],
           excess as [eb er], left as [lb lr].
  unfold plus_credit in *; simpl in *.
  assert (Hb : lb = fb + cb + eb) by (inversion Hleft; lia).
  assert (Hr : lr = fr + cr + er) by (inversion Hleft; lia).
  subst lb lr.
  exists {| bytes := cb + eb; records := cr + er |}, {| bytes := eb; records := er |}.
  unfold spend; simpl.
  assert (P : (fb <=? fb + cb + eb) = true) by (apply Nat.leb_le; lia).
  assert (Q : (fr <=? fr + cr + er) = true) by (apply Nat.leb_le; lia).
  assert (R : (cb <=? cb + eb) = true) by (apply Nat.leb_le; lia).
  assert (S : (cr <=? cr + er) = true) by (apply Nat.leb_le; lia).
  rewrite P, Q, R, S; simpl.
  replace (fb+cb+eb-fb) with (cb+eb) by lia.
  replace (fr+cr+er-fr) with (cr+er) by lia.
  replace (cb+eb-cb) with eb by lia.
  replace (cr+er-cr) with er by lia.
  auto.
Qed.

Print Assumptions prepare_does_not_replace_agreeing_normals.
Print Assumptions acknowledged_bound_survives_one_lost_copy.
Print Assumptions agreeing_receipts_do_not_override_inconsistent_same_serial.
Print Assumptions checked_end_must_cover_chosen_head.
Print Assumptions newer_raw_head_cannot_shadow_exact_choice.
Print Assumptions verified_prefix_does_not_depend_on_suffix.
Print Assumptions absent_selector_is_not_an_empty_inventory.
Print Assumptions unrelated_root_selection_preserves_pending.
Print Assumptions coverage_must_match_exact_pending_head.
Print Assumptions only_exact_coverage_clears_held_bound.
Print Assumptions same_receipt_clear_needs_exact_coverage.
Print Assumptions prepared_clear_preserves_old_bound.
Print Assumptions acknowledged_clear_keeps_receipt_and_suppresses_raw_replay.
Print Assumptions admitted_append_leaves_fold_and_cleanup.

Section OrderedFrames.
Context {Digest Frame : Type}.
Variable advance : Digest -> Frame -> Digest.
(* Collision resistance is a premise on the fixed-format hash step, not a
   property proved here about BLAKE3 or the record decoder. *)
Hypothesis step_unique : forall prior next left right,
  advance prior left = advance next right -> prior = next /\ left = right.

Theorem same_length_commitment_binds_ordered_frames : forall left right prior next,
  length left = length right ->
  List.fold_left advance left prior = List.fold_left advance right next ->
  prior = next /\ left = right.
Proof.
  induction left using List.rev_ind; intros right prior next Size Equal.
  - destruct right; [exact (conj Equal eq_refl)|discriminate].
  - destruct right using List.rev_ind; [rewrite List.app_length in Size; simpl in Size; lia|].
    repeat rewrite List.app_length in Size.
    repeat rewrite List.fold_left_app in Equal; simpl in Equal.
    apply step_unique in Equal as [Prefix Last].
    destruct (IHleft right prior next ltac:(simpl in Size; lia) Prefix) as [Start Rows].
    now subst.
Qed.

Theorem selected_prefix_ignores_only_unselected_suffix : forall (rows suffix : list Frame) start,
  List.fold_left advance (List.firstn (length rows) (rows ++ suffix)) start =
  List.fold_left advance rows start.
Proof.
  intros. rewrite List.firstn_app, List.firstn_all, Nat.sub_diag. simpl.
  now rewrite List.app_nil_r.
Qed.
End OrderedFrames.

Print Assumptions same_length_commitment_binds_ordered_frames.
Print Assumptions selected_prefix_ignores_only_unselected_suffix.

(* The caller selects the last head sequence h. A nonempty checked lane
   numbers data, entry, and historical head from the uniquely determined
   first record. These statements do not prove the byte framing. *)
Lemma selected_triple_window_unique first second count h :
  0 < count -> h = first + 3 * count - 1 -> h = second + 3 * count - 1 ->
  first = second.
Proof. lia. Qed.

Lemma selected_triple_slot_stays_in_window first count slot role :
  slot < count -> role < 3 ->
  first <= first + 3 * slot + role <= first + 3 * count - 1.
Proof. lia. Qed.

(* Classification and replay publish no intermediate authority. Only the
   exact result of all three checks can be returned. Resource availability
   is modeled here, not the allocator or kernel call stack. *)
Definition finish_admission {A : Type}
    (classification replay root_scratch : bool) (verified : option A) : option A :=
  if classification && replay && root_scratch then verified else None.

Lemma failed_reservation_is_not_admission {A : Type} c r s (verified : option A) :
  c = false \/ r = false \/ s = false -> finish_admission c r s verified = None.
Proof. destruct c, r, s; simpl; intuition discriminate. Qed.

Lemma separated_checks_do_not_change_admitted_authority {A : Type} (verified : option A) :
  finish_admission true true true verified = verified.
Proof. reflexivity. Qed.

Print Assumptions selected_triple_window_unique.
Print Assumptions selected_triple_slot_stays_in_window.
Print Assumptions failed_reservation_is_not_admission.
Print Assumptions separated_checks_do_not_change_admitted_authority.

(* The filesystem stop alone does not close the Pool replay frontier. This
   models the event order, not raw widths, checksums, or the Linux scanner.
   Coverage goes through the independent Pool receipt, while a deletion
   handoff may change the view without changing that receipt. *)
Module PoolFrontier.
Import ListNotations.
Inductive Event := Stage | Require (value : nat).
Fixpoint observe (initial : nat) (events : list Event) : nat :=
  match events with
  | [] => initial
  | Stage :: rest => observe initial rest
  | Require n :: rest => observe n rest
  end.

(* The old bound alone cannot tell an unused stage from a durable Pool
   action after it, even with no change to the selected filesystem head. *)
Theorem filesystem_stop_alone_cannot_choose_pool_view initial newer
    (read_at_stop : nat) :
  initial <> newer ->
  ~ (read_at_stop = observe initial [Stage] /\
     read_at_stop = observe initial [Stage; Require newer]).
Proof. simpl; intros Different [Old New]; congruence. Qed.

(* This restriction has to hold cursor every publishing path under the same
   custody. A required action may publish only when the authenticated
   frontier includes it. Volatile checks or successful decoding of the
   preceding frame cannot establish this property. *)
Inductive Admissible : nat -> nat -> list Event -> Prop :=
| Empty : forall horizon cursor, Admissible horizon cursor []
| Staged : forall horizon cursor rest, Admissible horizon (S cursor) rest ->
    Admissible horizon cursor (Stage :: rest)
| Required : forall horizon cursor value rest, cursor < horizon ->
    Admissible horizon (S cursor) rest -> Admissible horizon cursor (Require value :: rest).

Theorem authenticated_horizon_excludes_required_suffix horizon cursor events :
  Admissible horizon cursor events -> forall initial,
    observe initial (firstn (horizon - cursor) events) = observe initial events.
Proof.
  intros H; induction H as [h cursor | h cursor rest H IH | h cursor value rest Within H IH].
  - now destruct (h - cursor).
  - intros initial. destruct (Nat.lt_ge_cases cursor h) as [Within|Outside].
    + replace (h - cursor) with (S (h - S cursor)) by lia. simpl. apply IH.
    + replace (h - cursor) with 0 by lia.
      specialize (IH initial). replace (h - S cursor) with 0 in IH by lia. exact IH.
  - intros initial. replace (h - cursor) with (S (h - S cursor)) by lia. simpl. apply IH.
Qed.

Theorem required_action_cannot_follow_closed_horizon horizon cursor newer rest :
  horizon <= cursor -> ~ Admissible horizon cursor (Require newer :: rest).
Proof. intros Closed H; inversion H; lia. Qed.
(* A zero header at the verified scan end permits ordinary writable
   admission. An exact older-normal roster with a newer overwrite witness
   permits only named repair. Every other nonzero stop is ambiguous, not
   evidence that required Pool actions end at the filesystem bound. *)
Inductive WritableTail := ZeroStop | WitnessedStage | AmbiguousTail.
Inductive TailAuthority := Append | RepairOnly | Refuse.
Definition writable_tail_authority (tail : WritableTail) (verified : bool) : TailAuthority :=
  if verified then
    match tail with
    | ZeroStop => Append
    | WitnessedStage => RepairOnly
    | AmbiguousTail => Refuse
    end
  else Refuse.

Theorem ambiguous_tail_cannot_restore_an_old_pool_writer verified :
  writable_tail_authority AmbiguousTail verified = Refuse.
Proof. now destruct verified. Qed.

Theorem only_a_verified_zero_stop_enables_append tail verified :
  writable_tail_authority tail verified = Append -> tail = ZeroStop /\ verified = true.
Proof. now destruct tail, verified. Qed.

Theorem selected_witness_permits_only_verified_repair verified :
  writable_tail_authority WitnessedStage verified = RepairOnly -> verified = true.
Proof. now destruct verified. Qed.

End PoolFrontier.

Print Assumptions PoolFrontier.filesystem_stop_alone_cannot_choose_pool_view.
Print Assumptions PoolFrontier.authenticated_horizon_excludes_required_suffix.
Print Assumptions PoolFrontier.required_action_cannot_follow_closed_horizon.
Print Assumptions PoolFrontier.ambiguous_tail_cannot_restore_an_old_pool_writer.
Print Assumptions PoolFrontier.only_a_verified_zero_stop_enables_append.
Print Assumptions PoolFrontier.selected_witness_permits_only_verified_repair.

(* One already selected overwrite strand. The only event still staged by
   its witness is an adjacent triple in the same bound/receipt lifetime.
   Selector decode, locking, and exact guard coverage are refinement
   obligations; this is not a proof about Linux I/O. *)
Module WitnessedOverwriteCut.
Import ListNotations.
Import PoolFrontier.

Inductive Phase := Settled | WitnessOnly | OneNormal.
Inductive Step := StageNext | SelectNext | AbandonStage | FinishSelection | PublishPool.
Definition step phase action : option Phase :=
  match phase, action with
  | Settled, StageNext => Some WitnessOnly
  | WitnessOnly, SelectNext => Some OneNormal
  | WitnessOnly, AbandonStage => Some Settled
  | OneNormal, FinishSelection | Settled, PublishPool => Some Settled
  | _, _ => None
  end.

Theorem no_pool_mutation_while_overwrite_witness_unresolved phase :
  phase <> Settled -> step phase PublishPool = None.
Proof. destruct phase; simpl; intuition. Qed.

(* Reads of required frames still must succeed. In this model an unreadable
   suffix is represented by eliminating it from the available scan. Exposing
   the predecessor is sound here because staged overwrite bytes have no
   Pool effect and because a Pool-changing step first resolves the witness. *)
Theorem old_normals_ignore_only_the_staged_overwrite initial :
  observe initial [] = observe initial [Stage; Stage; Stage].
Proof. reflexivity. Qed.

Definition may_clip phase selected_head witness_head receipt_head verified : bool :=
  match phase with
  | WitnessOnly => verified && (receipt_head <? selected_head) &&
      (witness_head =? selected_head + 3)
  | _ => false
  end.

Theorem clipping_requires_old_verified_head_and_older_receipt
    phase head witness birth verified :
  may_clip phase head witness birth verified = true ->
  phase = WitnessOnly /\ verified = true /\ birth < head /\ witness = head + 3.
Proof.
  destruct phase; simpl; try discriminate.
  intros H. apply andb_true_iff in H as [H Next]. apply andb_true_iff in H as [H Birth].
  now apply Nat.ltb_lt in Birth; apply Nat.eqb_eq in Next.
Qed.

Theorem published_append_is_never_clipped head witness birth verified :
  may_clip OneNormal head witness birth verified = false.
Proof. reflexivity. Qed.

(* The writable case starts only after the old prefix and filesystem root
   have authenticated under exclusive custody. A completed first barrier
   makes the zero stop survive a cut independently of the witness write. *)
Inductive Abandonment := WitnessWithSuffix | WitnessWithStop | OldWithStop.
Inductive RepairWrite := PersistStop | RetireWitness.
Definition repair state action : option Abandonment :=
  match state, action with
  | WitnessWithSuffix, PersistStop | WitnessWithStop, PersistStop => Some WitnessWithStop
  | WitnessWithStop, RetireWitness => Some OldWithStop
  | _, _ => None
  end.

Theorem retiring_the_witness_requires_a_durable_stop state :
  repair state RetireWitness = Some OldWithStop -> state = WitnessWithStop.
Proof. destruct state; simpl; congruence. Qed.

Theorem a_completed_stop_can_be_repaired_again :
  repair WitnessWithStop PersistStop = Some WitnessWithStop /\
  repair WitnessWithStop RetireWitness = Some OldWithStop.
Proof. now split. Qed.
(* A failed witness rewrite may leave neither witness. Full ordinary Pool
   replay and named filesystem admission have already checked the view;
   a reread must still find the exact zero header after the selected head.
   This action cannot turn an unproved suffix into a stop. Its only effect
   is to copy the agreeing normal authority back to the witness slot. *)
Definition restore_missing_witness
    (a b : nat) (w : option nat) (zero prefix_verified owned : bool)
    : option nat :=
  match w with
  | Some _ => None
  | None => if (a =? b) && zero && prefix_verified && owned then Some a else None
  end.

Theorem restored_witness_names_both_existing_normals a b w zero verified owned n :
  restore_missing_witness a b w zero verified owned = Some n ->
  a = n /\ b = n /\ w = None /\ zero = true /\ verified = true /\ owned = true.
Proof.
  destruct w; simpl; try discriminate.
  destruct (a =? b) eqn:Agree; destruct zero, verified, owned;
    simpl; try discriminate.
  intros H; inversion H; subst n. apply Nat.eqb_eq in Agree; intuition.
Qed.

Theorem lost_witness_without_a_stop_cannot_discard_records a b verified owned :
  restore_missing_witness a b None false verified owned = None.
Proof. unfold restore_missing_witness; now destruct (a =? b). Qed.

(* If the next attempt also tears the witness, the old normals and stop
   still authorize the same retry, not a new selected choice. *)
Theorem torn_repair_retries_the_same_choice n :
  restore_missing_witness n n None true true true = Some n.
Proof. unfold restore_missing_witness; now rewrite Nat.eqb_refl. Qed.
End WitnessedOverwriteCut.

Print Assumptions WitnessedOverwriteCut.no_pool_mutation_while_overwrite_witness_unresolved.
Print Assumptions WitnessedOverwriteCut.old_normals_ignore_only_the_staged_overwrite.
Print Assumptions WitnessedOverwriteCut.clipping_requires_old_verified_head_and_older_receipt.
Print Assumptions WitnessedOverwriteCut.published_append_is_never_clipped.
Print Assumptions WitnessedOverwriteCut.retiring_the_witness_requires_a_durable_stop.
Print Assumptions WitnessedOverwriteCut.a_completed_stop_can_be_repaired_again.
Print Assumptions WitnessedOverwriteCut.restored_witness_names_both_existing_normals.
Print Assumptions WitnessedOverwriteCut.lost_witness_without_a_stop_cannot_discard_records.
Print Assumptions WitnessedOverwriteCut.torn_repair_retries_the_same_choice.

(* A candidate use of the existing selecting roster, not a second selector.
   Modes and end positions stand for exact, decoded roster identities.
   Seeing an open mode is not authorization for a running owner to append:
   it must also have completed the normal-copy barrier. *)
Module ExclusiveOverwriteFrontier.
Import ListNotations.
Import PoolFrontier.

Definition may_close (required_end selected_end : nat)
    (verified same_lifetime exclusively_owned : bool) : bool :=
  (required_end <=? selected_end) && verified && same_lifetime && exclusively_owned.

Theorem no_closure_after_end_or_without_exact_prefix required_end selected_end
    verified same_lifetime owned :
  may_close required_end selected_end verified same_lifetime owned = true ->
  required_end <= selected_end /\ verified = true /\ same_lifetime = true /\ owned = true.
Proof.
  unfold may_close. intros H.
  apply andb_true_iff in H as [H Owned]. apply andb_true_iff in H as [H Lifetime].
  apply andb_true_iff in H as [H Verified].
  apply Nat.leb_le in H. intuition.
Qed.

Inductive Phase := Closed | ExitWitness | ExitOneNormal | Open.
Inductive Action := StageExit | SelectExit | SettleExit | RequireTail.

Definition can_pass_to_open (prefix_verified exact_zero owned : bool) : bool :=
  prefix_verified && exact_zero && owned.

Definition advance (phase : Phase) (action : Action) : option Phase :=
  match phase, action with
  | Closed, StageExit => Some ExitWitness
  | ExitWitness, SelectExit => Some ExitOneNormal
  | ExitOneNormal, SettleExit | Open, RequireTail => Some Open
  | _, _ => None
  end.

Definition start_exit phase prefix_verified exact_zero owned :=
  if can_pass_to_open prefix_verified exact_zero owned
  then advance phase StageExit else None.

(* One selecting normal can expose an open choice. A witness alone, even
   a complete exit witness, never selects it. A new owner that resumes an
   exit has to finish the roster before making a Pool record necessary. *)
Definition clips_at_selected_end (phase : Phase) : bool :=
  match phase with Closed | ExitWitness => true | _ => false end.

Fixpoint execute (phase : Phase) (actions : list Action) : option Phase :=
  match actions with
  | [] => Some phase
  | action :: rest =>
      match advance phase action with
      | None => None
      | Some next => execute next rest
      end
  end.

Theorem no_required_pool_record_until_exit_settles phase :
  advance phase RequireTail = Some Open -> phase = Open.
Proof. now destruct phase. Qed.

Lemma open_tail_is_monotonic actions phase :
  execute Open actions = Some phase -> phase = Open.
Proof.
  induction actions as [|action rest IH]; simpl; intros H.
  - now inversion H.
  - destruct action; try discriminate. now apply IH in H.
Qed.

Theorem any_admitted_required_tail_precludes_clipping phase actions recovered :
  execute phase actions = Some recovered -> In RequireTail actions ->
  clips_at_selected_end recovered = false.
Proof.
  revert phase recovered; induction actions as [|action rest IH];
    simpl; intros phase recovered Run Contains; [contradiction|].
  destruct (advance phase action) as [next|] eqn:Step; try discriminate.
  destruct Contains as [Required|Later].
  - subst action; assert (phase = Open) by (destruct phase; simpl in Step;
      try discriminate; reflexivity). subst phase. inversion Step; subst next.
    apply open_tail_is_monotonic in Run. now subst recovered.
  - eapply IH; eauto.
Qed.

(* An exact closed horizon can ignore an arbitrary unselected stage, but
   only when the required-prefix invariant holds at that end. The
   invariant must be established by the publishers, not by reading a
   shorter prefix and assuming the remaining events are staging. *)
Theorem closed_horizon_discards_only_nonrequired_tail phase horizon start events initial :
  clips_at_selected_end phase = true -> Admissible horizon start events ->
  observe initial (firstn (horizon - start) events) = observe initial events.
Proof. intros _ Admitted. now apply authenticated_horizon_excludes_required_suffix. Qed.

(* If exit's first normal was selected, recovering as closed could hide an
   independently required reservation/deletion in a later open lifetime.
   After a torn exit with old selection, neither an exit witness nor a
   dusty successor extent may be used in place of verifying the old data. *)
Theorem exit_requires_verified_prefix_and_durable_stop phase prefix zero owned :
  start_exit phase prefix zero owned = Some ExitWitness ->
  phase = Closed /\ prefix = true /\ zero = true /\ owned = true.
Proof. unfold start_exit, can_pass_to_open; now destruct phase, prefix, zero, owned. Qed.

Definition selected_view (phase : Phase) (verified : bool)
    (selected_end : nat) : option nat :=
  if clips_at_selected_end phase && verified then Some selected_end else None.

Theorem unverified_selected_bytes_never_allow_short_replay phase selected_end :
  selected_view phase false selected_end = None.
Proof. now destruct phase. Qed.

Theorem exit_witness_keeps_closed_but_first_normal_requires_open_scan :
  clips_at_selected_end ExitWitness = true /\ clips_at_selected_end ExitOneNormal = false
  /\ advance ExitOneNormal RequireTail = None.
Proof. repeat split. Qed.
End ExclusiveOverwriteFrontier.

Print Assumptions ExclusiveOverwriteFrontier.no_closure_after_end_or_without_exact_prefix.
Print Assumptions ExclusiveOverwriteFrontier.no_required_pool_record_until_exit_settles.
Print Assumptions ExclusiveOverwriteFrontier.any_admitted_required_tail_precludes_clipping.
Print Assumptions ExclusiveOverwriteFrontier.closed_horizon_discards_only_nonrequired_tail.
Print Assumptions ExclusiveOverwriteFrontier.exit_requires_verified_prefix_and_durable_stop.
Print Assumptions ExclusiveOverwriteFrontier.exit_witness_keeps_closed_but_first_normal_requires_open_scan.
Print Assumptions ExclusiveOverwriteFrontier.unverified_selected_bytes_never_allow_short_replay.
