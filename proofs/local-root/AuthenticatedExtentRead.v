(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.

(* One plain, untransformed extent in a selected view. The mapping is
   authenticated independently of the payload returned by the member. *)
Record file_range := FileRange {
  view : nat;
  dataset : nat;
  inode : nat;
  version : nat;
  logical_offset : nat;
  logical_length : nat;
}.

Record address := Address {
  pool_incarnation : nat;
  member : nat;
  topology : nat;
  member_offset : nat;
  birth : nat;
}.

Record frame := Frame {
  place : address;
  frame_length : nat;
  payload_length : nat;
}.

Definition range_eq (a b : file_range) : {a = b} + {a <> b}.
Proof. decide equality; apply Nat.eq_dec. Defined.
Definition address_eq (a b : address) : {a = b} + {a <> b}.
Proof. decide equality; apply Nat.eq_dec. Defined.
Definition frame_eq (a b : frame) : {a = b} + {a <> b}.
Proof. decide equality; [apply Nat.eq_dec | apply Nat.eq_dec | apply address_eq]. Defined.

Section Read.
  Context {Byte Digest : Type}.
  Variable hash_stored : list Byte -> Digest.
  Variable digest_eq : forall a b : Digest, {a = b} + {a <> b}.

  Record reference := Reference {
    requested_range : file_range;
    expected_frame : frame;
    confirmed_digest : Digest;
  }.

  Record observation := Observed {
    (* Source comes from the admitted member lease, not from disk bytes. *)
    source : address;
    header : frame;
    complete_plain_envelope : bool;
    payload : list Byte;
  }.

  Definition reference_eq (a b : reference) : {a = b} + {a <> b}.
  Proof. decide equality; first [apply digest_eq | apply frame_eq | apply range_eq]. Defined.

  (* 'current' is the authenticated reference for the requested range at
     completion, either in the pinned view or revalidated by its owner.
     None means that this view no longer authorizes the range. *)
  Definition read_extent request admitted current observed :=
    match current with
    | None => None
    | Some selected =>
        if reference_eq admitted selected then
        if range_eq request (requested_range selected) then
        if address_eq (source observed) (place (expected_frame selected)) then
        if frame_eq (header observed) (expected_frame selected) then
        if complete_plain_envelope observed then
        if length (payload observed) =? payload_length (expected_frame selected) then
        if length (payload observed) =? logical_length request then
        if digest_eq (hash_stored (payload observed)) (confirmed_digest selected)
        then Some (payload observed) else None
        else None else None else None else None else None else None else None
    end.

  Lemma read_extent_exact request admitted selected obs returned :
    read_extent request admitted (Some selected) obs = Some returned <->
    admitted = selected /\
    request = requested_range selected /\
    source obs = place (expected_frame selected) /\
    header obs = expected_frame selected /\
    complete_plain_envelope obs = true /\
    length (payload obs) = payload_length (expected_frame selected) /\
    length (payload obs) = logical_length request /\
    hash_stored (payload obs) = confirmed_digest selected /\
    returned = payload obs.
  Proof.
    unfold read_extent.
    destruct (reference_eq admitted selected),
      (range_eq request (requested_range selected)),
      (address_eq (source obs) (place (expected_frame selected))),
      (frame_eq (header obs) (expected_frame selected)),
      (complete_plain_envelope obs) eqn:Envelope,
      (length (payload obs) =? payload_length (expected_frame selected)) eqn:Stored,
      (length (payload obs) =? logical_length request) eqn:Logical,
      (digest_eq (hash_stored (payload obs)) (confirmed_digest selected));
      rewrite ?Nat.eqb_eq in Stored, Logical;
      rewrite ?Nat.eqb_neq in Stored, Logical;
      split; intros H; try discriminate; firstorder congruence.
  Qed.

  (* This is a local cryptographic premise, not injectivity of a finite
     digest for arbitrary inputs. The publisher separately establishes that
     its expected bytes belong to the selected extent. *)
  Theorem success_returns_the_published_payload request admitted selected obs returned expected :
    read_extent request admitted (Some selected) obs = Some returned ->
    hash_stored expected = confirmed_digest selected ->
    (hash_stored (payload obs) = hash_stored expected -> payload obs = expected) ->
    returned = expected.
  Proof.
    intros Valid Published NoCollision.
    apply read_extent_exact in Valid as [_ [_ [_ [_ [_ [_ [_ [DigestMatches ->]]]]]]]].
    apply NoCollision. now rewrite DigestMatches, Published.
  Qed.

  Theorem incomplete_envelope_refuses request admitted selected obs :
    complete_plain_envelope obs = false ->
    read_extent request admitted (Some selected) obs = None.
  Proof.
    intros Incomplete. destruct (read_extent request admitted (Some selected) obs) eqn:E; [|reflexivity].
    apply read_extent_exact in E as [_ [_ [_ [_ [Complete _]]]]]. congruence.
  Qed.

  Theorem missing_selected_reference_refuses request admitted obs :
    read_extent request admitted None obs = None.
  Proof. reflexivity. Qed.

  Theorem changed_reference_refuses request admitted selected obs :
    admitted <> selected -> read_extent request admitted (Some selected) obs = None.
  Proof.
    intros Changed. destruct (read_extent request admitted (Some selected) obs) eqn:E; [|reflexivity].
    apply read_extent_exact in E as [Equals _]. contradiction.
  Qed.

  Theorem correct_bytes_from_the_wrong_source_refuse request admitted selected obs :
    source obs <> place (expected_frame selected) ->
    read_extent request admitted (Some selected) obs = None.
  Proof.
    intros Wrong. destruct (read_extent request admitted (Some selected) obs) eqn:E; [|reflexivity].
    apply read_extent_exact in E as [_ [_ [Equals _]]]. contradiction.
  Qed.

  Theorem an_old_birth_at_the_same_offset_refuses request admitted selected obs :
    birth (place (header obs)) <> birth (place (expected_frame selected)) ->
    read_extent request admitted (Some selected) obs = None.
  Proof.
    intros Old. destruct (read_extent request admitted (Some selected) obs) eqn:E; [|reflexivity].
    apply read_extent_exact in E as [_ [_ [_ [Exact _]]]]. now rewrite Exact in Old.
  Qed.

  Theorem a_digest_mismatch_refuses request admitted selected obs :
    hash_stored (payload obs) <> confirmed_digest selected ->
    read_extent request admitted (Some selected) obs = None.
  Proof.
    intros Wrong. destruct (read_extent request admitted (Some selected) obs) eqn:E; [|reflexivity].
    apply read_extent_exact in E as [_ [_ [_ [_ [_ [_ [_ [DigestMatches _]]]]]]]]. contradiction.
  Qed.
End Read.
