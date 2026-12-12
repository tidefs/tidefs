(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.

(* One observation. Each slot is the result of reading that exact member
   through the normal singleton get, not a proof that some member matched.
   For an eligible singleton, a full scan sees this same slot. No result or
   witness is carried from before the payload to the after-read observation. *)
Section Observation.
  Variable read_slot : nat -> option nat.
  Variable singleton : nat -> bool.

  Definition accepts wanted observed :=
    match observed with Some value => Nat.eqb wanted value | None => false end.

  Definition witnessed wanted slot :=
    singleton slot && accepts wanted (read_slot slot).

  Definition target_check wanted slot := accepts wanted (read_slot slot).
  Definition reuse_check wanted slot := witnessed wanted slot || target_check wanted slot.

  Theorem only_the_exact_observed_target_can_be_reused wanted slot :
    witnessed wanted slot = true -> singleton slot = true /\ read_slot slot = Some wanted.
  Proof.
    unfold witnessed, accepts. destruct (read_slot slot) as [value|].
    - intros H. apply andb_true_iff in H as [S W].
      apply Nat.eqb_eq in W. split; [exact S|now subst].
    - rewrite andb_false_r. discriminate.
  Qed.

  Theorem reuse_preserves_each_target_check wanted slot :
    reuse_check wanted slot = target_check wanted slot.
  Proof. unfold reuse_check, witnessed, target_check; now destruct (accepts wanted (read_slot slot)), (singleton slot). Qed.
End Observation.

Theorem two_fresh_observations_preserve_refusal before after single wanted slot :
  (reuse_check before single wanted slot && reuse_check after single wanted slot) =
  (target_check before wanted slot && target_check after wanted slot).
Proof. now rewrite !reuse_preserves_each_target_check. Qed.

(* Each observed sole slot must be exact for its own side. The model assumes
   the member cannot change between the scan and target check on that side.
   Other topologies keep taking the two separate observations. *)
Definition bracketed_read before after exact_payload :=
  before && exact_payload && after.

Theorem reuse_one_read_on_each_side only_slot wanted before after payload :
  bracketed_read (reuse_check before only_slot wanted 0)
                 (reuse_check after only_slot wanted 0) payload =
  bracketed_read (target_check before wanted 0)
                 (target_check after wanted 0) payload.
Proof. unfold bracketed_read; now rewrite !reuse_preserves_each_target_check. Qed.

Theorem a_changed_or_unreadable_final_slot_still_refuses
    only_slot wanted before after payload :
  after 0 <> Some wanted ->
  bracketed_read (reuse_check before only_slot wanted 0)
                 (reuse_check after only_slot wanted 0) payload = false.
Proof.
  intro H. rewrite reuse_one_read_on_each_side. unfold bracketed_read.
  assert (after_refused : target_check after wanted 0 = false).
  { unfold target_check, accepts. destruct (after 0) as [value|]; [|reflexivity].
    apply Nat.eqb_neq. intro E. apply H. now subst. }
  now rewrite after_refused, andb_false_r.
Qed.

(* One scan, with identical wire values either decoded or compared exactly.
   A cached result comes from a successful full validation in that same
   scan. Different bytes always take the original decoder. *)
Section IdenticalReceiptCopies.
  Context {wire receipt : Type}.
  Variable wire_eq : forall a b : wire, {a = b} + {a <> b}.
  Variable validate : wire -> option receipt.

  Definition validate_copy first known bytes :=
    if wire_eq bytes first then Some known else validate bytes.

  Theorem exact_wire_reuse_preserves_validation first known bytes :
    validate first = Some known -> validate_copy first known bytes = validate bytes.
  Proof.
    intro Valid. unfold validate_copy. destruct (wire_eq bytes first);
      [now subst|reflexivity].
  Qed.

  Theorem exact_wire_reuse_preserves_all_copy_results first known copies :
    validate first = Some known ->
    map (validate_copy first known) copies = map validate copies.
  Proof.
    intro Valid. induction copies as [|bytes rest IH]; [reflexivity|].
    simpl. now rewrite (exact_wire_reuse_preserves_validation first known bytes Valid), IH.
  Qed.
End IdenticalReceiptCopies.

(* The same proof applies to a whole roster if each shortcut names its own
   exact sole slot. An observed copy on one member never clears another. *)
Theorem full_roster_preserves_both_target_checks before after single wanted slots payload :
  bracketed_read (forallb (reuse_check before single wanted) slots)
                 (forallb (reuse_check after single wanted) slots) payload =
  bracketed_read (forallb (target_check before wanted) slots)
                 (forallb (target_check after wanted) slots) payload.
Proof.
  assert (Same : forall reads, forallb (reuse_check reads single wanted) slots =
                               forallb (target_check reads wanted) slots).
  { intros reads. induction slots as [|s tail IH]; [reflexivity|].
    simpl. now rewrite reuse_preserves_each_target_check, IH. }
  now rewrite (Same before), (Same after).
Qed.

(* The adapter supplies the exact current receipt identity and its logical
   length only after strict observation. record_ok stands for the checked
   plain singleton record, its framed bounds, and lack of fallback. A debit
   represents an issued body read, not successful delivery. *)
Definition admit_plain_body remaining_reads remaining_bytes receipt_len stored_len record_ok :=
  record_ok && (0 <? remaining_reads) &&
  (stored_len =? receipt_len) && (stored_len <=? remaining_bytes).

Definition finish_bounded_body issued before after exact_payload :=
  issued && bracketed_read true (before =? after) exact_payload.

Theorem admitted_body_fits_before_issue reads bytes receipt_len stored_len record_ok :
  admit_plain_body reads bytes receipt_len stored_len record_ok = true ->
  record_ok = true /\ 0 < reads /\ stored_len = receipt_len /\ stored_len <= bytes.
Proof.
  unfold admit_plain_body. rewrite !andb_true_iff, Nat.ltb_lt, Nat.eqb_eq, Nat.leb_le.
  tauto.
Qed.

Theorem smaller_receipt_does_not_admit_a_larger_body reads bytes receipt_len stored_len record_ok :
  receipt_len < stored_len ->
  admit_plain_body reads bytes receipt_len stored_len record_ok = false.
Proof.
  intros Larger. destruct (admit_plain_body reads bytes receipt_len stored_len record_ok) eqn:Admitted;
    [|reflexivity].
  apply admitted_body_fits_before_issue in Admitted as [_ [_ [Equal _]]].
  subst stored_len. now apply Nat.lt_irrefl in Larger.
Qed.

Theorem no_delivery_without_issue_and_fresh_authority issued before after exact_payload :
  finish_bounded_body issued before after exact_payload = true ->
  issued = true /\ before = after /\ exact_payload = true.
Proof.
  unfold finish_bounded_body, bracketed_read. cbn.
  now rewrite !andb_true_iff, Nat.eqb_eq.
Qed.

Print Assumptions admitted_body_fits_before_issue.
Print Assumptions smaller_receipt_does_not_admit_a_larger_body.
Print Assumptions no_delivery_without_issue_and_fresh_authority.

(* One post-publication observation. On a directly attached raw member
   with zero configured or attached replicas, the copy scan would see the
   exact slot already read by strict get. No reuse across a write, barrier,
   or a later request. The owning writer excludes intervening mutation;
   the model does not promise to detect spontaneous damage after a read. *)
Definition exact_publication_copy (expected : nat) observed :=
  match observed with Some value => Nat.eqb expected value | None => false end.

Definition scan_publication expected primary others :=
  exact_publication_copy expected primary &&
  forallb (exact_publication_copy expected) others.

Definition verify_publication (sole_slot : bool) expected primary others :=
  if sole_slot then exact_publication_copy expected primary
  else scan_publication expected primary others.

Theorem one_raw_slot_preserves_full_publication_check expected primary :
  verify_publication true expected primary nil = scan_publication expected primary nil.
Proof. unfold verify_publication, scan_publication. simpl. now rewrite andb_true_r. Qed.

Theorem raw_sole_slot_requires_exact_observed_bytes expected primary :
  verify_publication true expected primary nil = true -> primary = Some expected.
Proof.
  destruct primary as [value|]; simpl; [|discriminate].
  rewrite Nat.eqb_eq. now intros ->.
Qed.

Theorem multiple_slots_still_all_checked expected primary others :
  verify_publication false expected primary others = scan_publication expected primary others.
Proof. reflexivity. Qed.

Print Assumptions one_raw_slot_preserves_full_publication_check.
Print Assumptions raw_sole_slot_requires_exact_observed_bytes.
Print Assumptions multiple_slots_still_all_checked.

(* The imported owner's shared borrow keeps the I/O-class list, device
   identities, and fence unchanged. Both implementations call the same strict
   reader with the chosen ordered indices, or the same lifecycle reader. We
   do not model allocator failure, Rust borrows, receipt checks, or media I/O. *)
Section CurrentReadRouting.
  Context {payload error : Type}.
  Inductive routing_result :=
    | RoutingAbsent
    | RoutingPresent (value : payload)
    | RoutingError (reason : error).

  Variable matches_fence : nat -> nat -> bool.
  Variable strict_read : list nat -> routing_result.
  Variable lifecycle_read : routing_result.

  Definition keep_device fence index :=
    match fence with None => true | Some guid => negb (matches_fence guid index) end.

  Definition fenced_read filtered :=
    match filtered with
    | nil => lifecycle_read
    | _ => match strict_read filtered with
           | RoutingAbsent => lifecycle_read
           | result => result
           end
    end.

  Definition copied_route members fence :=
    let indices := filter (keep_device fence) members in
    match fence with None => strict_read indices | Some _ => fenced_read indices end.

  Definition borrowed_route members fence :=
    match fence with
    | None => strict_read members
    | Some guid => fenced_read (filter (keep_device (Some guid)) members)
    end.

  Theorem unfenced_filter_preserves_order members : filter (keep_device None) members = members.
  Proof. induction members; simpl; congruence. Qed.

  Theorem borrowed_route_preserves_results members fence :
    borrowed_route members fence = copied_route members fence.
  Proof.
    destruct fence; [reflexivity|].
    unfold borrowed_route, copied_route. now rewrite unfenced_filter_preserves_order.
  Qed.

  Theorem fenced_strict_errors_do_not_start_fallback head tail reason :
    strict_read (head :: tail) = RoutingError reason ->
    fenced_read (head :: tail) = RoutingError reason.
  Proof. simpl. now intros ->. Qed.
End CurrentReadRouting.

Print Assumptions unfenced_filter_preserves_order.
Print Assumptions borrowed_route_preserves_results.
Print Assumptions fenced_strict_errors_do_not_start_fallback.

(* The reread is a fresh Store result, including read and integrity errors.
   On different bytes re-run validation: a false equality alone does not
   distinguish changed, corrupt, and differently encoded equal receipts. *)
Section FreshReread.
  Context {wire receipt fault : Type}.
  Variable wire_eq : forall a b : wire, {a = b} + {a <> b}.
  Variable validate : wire -> fault + receipt.

  Definition validated_reread (read : fault + option wire) : fault + option receipt :=
    match read with
    | inl failure => inl failure
    | inr None => inr None
    | inr (Some bytes) =>
        match validate bytes with
        | inl failure => inl failure
        | inr parsed => inr (Some parsed)
        end
    end.

  Definition reuse_validated_reread first known (read : fault + option wire) :=
    match read with
    | inr (Some bytes) =>
        if wire_eq bytes first then inr (Some known) else validated_reread read
    | _ => validated_reread read
    end.

  Theorem exact_reread_keeps_verified_result first known read :
    validate first = inr known ->
    reuse_validated_reread first known read = validated_reread read.
  Proof.
    intros Valid. destruct read as [error|[bytes|]]; try reflexivity.
    unfold reuse_validated_reread. destruct (wire_eq bytes first);
      [subst; cbn; now rewrite Valid | reflexivity].
  Qed.
End FreshReread.

(* The cold singleton reader has a held member. The exact decoded receipt,
   the reservation from that same member, and the candidate Store record
   are separate observations. A candidate is never used merely because it
   is the latest framed PUT. The modeled digest denotes exact checked bytes. *)
Definition bind_cold_root held target_replay validated_record same_len
    (epoch receipt_epoch generation reserved digest record_digest : nat) :=
  held && target_replay && validated_record && same_len &&
  (epoch =? receipt_epoch) && (0 <? generation) && (generation <=? reserved) &&
  (digest =? record_digest).

Theorem cold_root_admission_requires_exact_authority
    held target_replay verified same_len epoch receipt_epoch gen reserved digest record_digest :
  bind_cold_root held target_replay verified same_len epoch receipt_epoch gen reserved
    digest record_digest = true ->
  held = true /\ target_replay = true /\ verified = true /\ same_len = true /\
  epoch = receipt_epoch /\ 0 < gen /\ gen <= reserved /\ digest = record_digest.
Proof.
  unfold bind_cold_root. intro H. repeat rewrite andb_true_iff in H.
  destruct H as [[[[[[[H1 H2] H3] H4] E] G] R] D].
  apply Nat.eqb_eq in E, D. apply Nat.ltb_lt in G. apply Nat.leb_le in R.
  now repeat split.
Qed.

Print Assumptions cold_root_admission_requires_exact_authority.

(* The I/O class routes the request but is not part of a direct singleton's
   physical key. Withhold a fast witness for any matching handoff. *)
Definition admits_singleton_witness key (handoffs : list (nat * nat)) :=
  negb (existsb (fun row => fst row =? key) handoffs).

Theorem same_slot_handoff_blocks_witness key class handoffs :
  In (key, class) handoffs -> admits_singleton_witness key handoffs = false.
Proof.
  intros Pending. unfold admits_singleton_witness.
  assert (existsb (fun row => fst row =? key) handoffs = true) as Hit.
  { apply existsb_exists. exists (key, class). split; [exact Pending|apply Nat.eqb_refl]. }
  now rewrite Hit.
Qed.

Print Assumptions same_slot_handoff_blocks_witness.
