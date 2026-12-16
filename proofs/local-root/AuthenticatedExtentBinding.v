(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Require Import AuthenticatedExtentRead.

(* The provider tags both successful member barrier coverage and its
   later media readback. A retry or ownership change gets a new ticket,
   even if the intended frame and payload have not changed. *)
Record install_ticket := InstallTicket { owner_epoch : nat; attempt : nat }.
Definition ticket_eq (a b : install_ticket) : {a = b} + {a <> b}.
Proof. decide equality; apply Nat.eq_dec. Defined.

Section Binding.
  Context {Byte Digest : Type}.
  Variable hash_stored : list Byte -> Digest.
  Variable digest_eq : forall a b : Digest, {a = b} + {a <> b}.

  Record barrier_evidence := Barrier {
    covered : install_ticket;
    sealed_frame : frame;
    (* Successful barrier completion, not submission. *)
    seal_order : nat;
  }.

  Record media_readback := Readback {
    read_for : install_ticket;
    (* Read submission, not the later delivery of its completion. *)
    read_order : nat;
    observed : @observation Byte;
  }.

  (* A successful barrier witness must cover the completed immutable write,
     not just share a device with it. The provider also establishes that
     the observation came from the member after that barrier, not from
     the staging buffer. The publisher checks provider event order within
     a ticket; neither provenance nor persistence follows from numbers. *)
  Definition certify_for_publication (ticket : install_ticket)
      (planned : @reference Digest) (barrier : option barrier_evidence)
      (readback : option media_readback) : option (@reference Digest) :=
    match barrier, readback with
    | Some seal, Some media =>
        if ticket_eq ticket (covered seal) then
        if frame_eq (expected_frame planned) (sealed_frame seal) then
        if ticket_eq ticket (read_for media) then
        if seal_order seal <? read_order media then
          match read_extent hash_stored digest_eq (requested_range planned)
              planned (Some planned) (observed media) with
          | Some _ => Some planned
          | None => None
          end
        else None else None else None else None
    | _, _ => None
    end.

  Theorem staging_without_a_barrier_cannot_certify ticket planned readback :
    certify_for_publication ticket planned None readback = None.
  Proof. reflexivity. Qed.

  Theorem a_barrier_without_media_readback_cannot_certify ticket planned barrier :
    certify_for_publication ticket planned barrier None = None.
  Proof. now destruct barrier. Qed.

  Theorem a_late_readback_cannot_certify_a_new_attempt ticket planned seal media :
    ticket <> read_for media ->
    certify_for_publication ticket planned (Some seal) (Some media) = None.
  Proof.
    intros Different. unfold certify_for_publication.
    destruct (ticket_eq ticket (covered seal)),
      (frame_eq (expected_frame planned) (sealed_frame seal)),
      (ticket_eq ticket (read_for media)); try reflexivity; contradiction.
  Qed.

  Theorem a_late_barrier_cannot_certify_a_new_attempt ticket planned seal media :
    ticket <> covered seal ->
    certify_for_publication ticket planned (Some seal) (Some media) = None.
  Proof.
    intros Different. unfold certify_for_publication.
    destruct (ticket_eq ticket (covered seal)); [contradiction | reflexivity].
  Qed.

  Theorem a_readback_at_or_before_the_barrier_cannot_certify ticket planned seal media :
    read_order media <= seal_order seal ->
    certify_for_publication ticket planned (Some seal) (Some media) = None.
  Proof.
    intros TooEarly. unfold certify_for_publication.
    destruct (ticket_eq ticket (covered seal)),
      (frame_eq (expected_frame planned) (sealed_frame seal)),
      (ticket_eq ticket (read_for media)); try reflexivity.
    apply Nat.ltb_ge in TooEarly. now rewrite TooEarly.
  Qed.

  Theorem a_seal_for_another_frame_cannot_certify ticket planned seal media :
    sealed_frame seal <> expected_frame planned ->
    certify_for_publication ticket planned (Some seal) (Some media) = None.
  Proof.
    intros Wrong. unfold certify_for_publication.
    destruct (ticket_eq ticket (covered seal)),
      (frame_eq (expected_frame planned) (sealed_frame seal)); congruence.
  Qed.

  Theorem certification_binds_the_exact_observed_payload ticket planned seal media certified :
    certify_for_publication ticket planned (Some seal) (Some media) = Some certified ->
    certified = planned /\
    ticket = covered seal /\
    ticket = read_for media /\
    seal_order seal < read_order media /\
    sealed_frame seal = expected_frame certified /\
    source (observed media) = place (expected_frame certified) /\
    header (observed media) = expected_frame certified /\
    complete_plain_envelope (observed media) = true /\
    hash_stored (payload (observed media)) = confirmed_digest certified.
  Proof.
    unfold certify_for_publication.
    destruct (ticket_eq ticket (covered seal)),
      (frame_eq (expected_frame planned) (sealed_frame seal)),
      (ticket_eq ticket (read_for media)),
      (seal_order seal <? read_order media) eqn:Order; try discriminate.
    destruct (read_extent hash_stored digest_eq (requested_range planned)
      planned (Some planned) (observed media)) as [bytes|] eqn:ReadbackResult;
      try discriminate.
    intros [= <-]. apply read_extent_exact in ReadbackResult.
    apply Nat.ltb_lt in Order. intuition congruence.
  Qed.

  (* Selection is still an input from the authenticated commit chain.
     Having a valid dependency is not permission to publish a successor. *)
  Theorem a_selected_certified_read_matches_media_readback
      ticket planned seal media certified later bytes :
    certify_for_publication ticket planned (Some seal) (Some media) = Some certified ->
    read_extent hash_stored digest_eq (requested_range certified)
      certified (Some certified) later = Some bytes ->
    (hash_stored (payload later) = hash_stored (payload (observed media)) ->
      payload later = payload (observed media)) ->
    bytes = payload (observed media).
  Proof.
    intros Bound Read NoCollision.
    apply certification_binds_the_exact_observed_payload in Bound as
      [_ [_ [_ [_ [_ [_ [_ [_ DigestMatches]]]]]]]].
    eapply success_returns_the_published_payload; eassumption.
  Qed.
End Binding.

(* The small-unit path selects one published digest row. A good sibling row
   gives no authority for another ordinal or for a different body birth. *)
Section UnitBinding.
  Context {Digest Byte : Type}.
  Variable digest_eq : forall a b : Digest, {a = b} + {a <> b}.
  Variable unit_hash : nat -> list Byte -> Digest.

  Definition release_unit selected_birth live_birth ordinal rows observed :=
    if Nat.eqb selected_birth live_birth then
      match nth_error rows ordinal with
      | Some expected =>
          if digest_eq (unit_hash ordinal observed) expected then Some observed else None
      | None => None
      end
    else None.

  Theorem released_unit_has_exact_birth_and_ordinal selected live n rows observed result :
    release_unit selected live n rows observed = Some result ->
    selected = live /\ nth_error rows n = Some (unit_hash n observed) /\ result = observed.
  Proof.
    unfold release_unit.
    destruct (Nat.eqb selected live) eqn:Birth; [|discriminate].
    destruct (nth_error rows n) as [digest|]; [|discriminate].
    destruct (digest_eq (unit_hash n observed) digest) as [<-|]; [|discriminate].
    apply Nat.eqb_eq in Birth. intros [= <-]. auto.
  Qed.

  Theorem unchanged_unit_result_needs_only_its_row selected live n first second observed :
    nth_error first n = nth_error second n ->
    release_unit selected live n first observed = release_unit selected live n second observed.
  Proof. unfold release_unit. intros Same. now rewrite Same. Qed.
End UnitBinding.

Print Assumptions released_unit_has_exact_birth_and_ordinal.
Print Assumptions unchanged_unit_result_needs_only_its_row.

(* One owner-local verified mapping. The location check remains necessary
   even if the root selector digest and object birth survive relocation. *)
Definition pair_current (cached live : frame) (cached_body live_body : frame) :=
  if frame_eq cached live then
    if frame_eq cached_body live_body then true else false
  else false.

Theorem no_cached_binding_after_a_frame_moves cached live cached_body live_body :
  pair_current cached live cached_body live_body = true ->
  cached = live /\ cached_body = live_body.
Proof.
  unfold pair_current.
  destruct (frame_eq cached live), (frame_eq cached_body live_body); intuition discriminate.
Qed.

Print Assumptions no_cached_binding_after_a_frame_moves.

(* Borrow a verified page table only under the same owner, manifest view,
   and receipt generation. Physical checks still use pair_current above. *)
Definition page_table_current cached_owner owner cached_view view cached_receipt receipt :=
  (Nat.eqb cached_owner owner && Nat.eqb cached_view view && Nat.eqb cached_receipt receipt)%bool.

Theorem a_cached_page_table_cannot_cross_owner_view_or_receipt co o cv v cr r :
  page_table_current co o cv v cr r = true -> co = o /\ cv = v /\ cr = r.
Proof.
  unfold page_table_current.
  rewrite !andb_true_iff, !Nat.eqb_eq. intuition.
Qed.

Print Assumptions a_cached_page_table_cannot_cross_owner_view_or_receipt.

(* Reuse admission is a performance hint. It compares both verified
   physical frames and the source of the open view. It grants no read. *)
Definition learn_repeated_pair same_source last next last_receipt next_receipt :=
  (same_source && pair_current last next last_receipt next_receipt)%bool.

Theorem reuse_requires_the_exact_verified_pair same_source last next lr nr :
  learn_repeated_pair same_source last next lr nr = true ->
  same_source = true /\ last = next /\ lr = nr.
Proof.
  unfold learn_repeated_pair.
  rewrite andb_true_iff. intros [Source Pair].
  apply no_cached_binding_after_a_frame_moves in Pair. auto.
Qed.

Print Assumptions reuse_requires_the_exact_verified_pair.

(* After OPEN, the receiver may post a clean page without taking the Pool
   owner lock. An exact live handle and a current manifest are still required.
   A false gate leaves the reply on the regular path, or refuses it while a
   native boundary is parked. This does not model Linux page-cache hits. *)
Definition buffered_reply_gate opted_in clean full_page exact_handle current_manifest
    (reader : nat) (parked : option nat) :=
  (opted_in && clean && full_page && exact_handle && current_manifest &&
    match parked with Some writer => negb (Nat.eqb reader writer) | None => true end)%bool.

Theorem buffered_post_requires_current_open_and_disjoint_writer o c full handle current inode parked :
  buffered_reply_gate o c full handle current inode parked = true ->
  handle = true /\ current = true /\ parked <> Some inode.
Proof.
  unfold buffered_reply_gate. rewrite !andb_true_iff.
  intros [[[[[_ _] _] Handle] Current] Disjoint].
  repeat split; try assumption.
  intros Same. rewrite Same, Nat.eqb_refl in Disjoint. discriminate.
Qed.

Print Assumptions buffered_post_requires_current_open_and_disjoint_writer.
