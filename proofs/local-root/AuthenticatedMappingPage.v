(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Require Import AuthenticatedExtentRead.
Import ListNotations.

Record page_key := PageKey {
  pool_instance : nat;
  scope_view : nat;
  scope_dataset : nat;
  scope_inode : nat;
  scope_version : nat;
  leaf_identity : nat;
}.

Definition select_key pool leaf (request : file_range) :=
  PageKey pool (view request) (dataset request) (inode request) (version request) leaf.

Definition page_key_eq (a b : page_key) : {a = b} + {a <> b}.
Proof. decide equality; apply Nat.eq_dec. Defined.

Section Page.
  Context {Digest : Type}.

  Record page := Page {
    key : page_key;
    entries : list (@reference Digest);
  }.

  (* Admission also charges retained bytes in the implementation. Here a
     slot holds only one leaf, with a bound on decoded fixed-size entries.
     Authentication includes checking the leaf against the selected parent,
     not just checking a digest supplied with the leaf itself. *)
  Definition retain cap (candidate : page) (authenticated : bool) : option page :=
    if authenticated && (length (entries candidate) <=? cap)
    then Some candidate else None.

  Definition matches request (entry : @reference Digest) :=
    if range_eq request (requested_range entry) then true else false.

  (* Caller still owns range authorization. None for the selected leaf is
     not evidence of a hole. Checked implementations can use an ordered
     search after validating that the leaf has no overlapping ranges. *)
  Definition lookup (cached : option page) pool selected_leaf request (clean_range : bool) :=
    match cached, selected_leaf with
    | Some cached_page, Some leaf =>
        if page_key_eq (key cached_page) (select_key pool leaf request) then
          if clean_range then
            match filter (matches request) (entries cached_page) with
            | [entry] => Some entry
            | _ => None
            end
          else None
        else None
    | _, _ => None
    end.

  Theorem retained_page_is_authenticated_and_bounded cap candidate authenticated held :
    retain cap candidate authenticated = Some held ->
    held = candidate /\ authenticated = true /\ length (entries held) <= cap.
  Proof.
    unfold retain. destruct (authenticated && (length (entries candidate) <=? cap)) eqn:E;
      [|discriminate]. intros [= <-]. apply andb_true_iff in E as [A B].
    apply Nat.leb_le in B. auto.
  Qed.

  Theorem lookup_uses_the_selected_page_and_one_exact_entry
      p pool leaf request clean entry :
    lookup (Some p) pool (Some leaf) request clean = Some entry ->
    key p = select_key pool leaf request /\ clean = true /\
    filter (matches request) (entries p) = [entry] /\
    In entry (entries p) /\ requested_range entry = request.
  Proof.
    unfold lookup. destruct (page_key_eq (key p) (select_key pool leaf request)); [|discriminate].
    destruct clean; [|discriminate].
    destruct (filter (matches request) (entries p)) as [|first rest] eqn:Rows;
      [discriminate|]. destruct rest; [|discriminate].
    intros [= <-]. assert (I : In first [first]) by now left.
    rewrite <- Rows, filter_In in I. destruct I as [InPage Exact].
    unfold matches in Exact. destruct (range_eq request (requested_range first));
      try discriminate. auto.
  Qed.

  Theorem changed_page_identity_is_not_a_hit p pool leaf request clean :
    key p <> select_key pool leaf request ->
    lookup (Some p) pool (Some leaf) request clean = None.
  Proof.
    intros Different. cbn [lookup].
    destruct (page_key_eq (key p) (select_key pool leaf request)); congruence.
  Qed.

  Theorem dirty_range_is_not_a_hit p pool leaf request :
    lookup (Some p) pool (Some leaf) request false = None.
  Proof. cbn [lookup]. now destruct (page_key_eq (key p) (select_key pool leaf request)). Qed.

  Theorem absent_parent_selection_is_not_a_hit p pool request clean :
    lookup (Some p) pool None request clean = None.
  Proof. reflexivity. Qed.
End Page.

Section ReadCompletion.
  Context {Byte Digest : Type}.
  Variable hash_stored : list Byte -> Digest.
  Variable digest_eq : forall a b : Digest, {a = b} + {a <> b}.

  (* The caller repeats the eligibility check under the authority for
     delivery. A cached leaf does not pin the data it describes. *)
  Definition complete_read cached pool selected_leaf request clean admitted observed :=
    read_extent hash_stored digest_eq request admitted
      (lookup cached pool selected_leaf request clean) observed.

  Theorem completion_needs_current_clean_range_and_exact_extent
      p pool leaf request clean admitted observed returned :
    complete_read (Some p) pool (Some leaf) request clean admitted observed = Some returned ->
    key p = select_key pool leaf request /\ clean = true /\
    In admitted (entries p) /\
    source observed = place (expected_frame admitted) /\
    hash_stored (payload observed) = confirmed_digest admitted.
  Proof.
    unfold complete_read.
    destruct (lookup (Some p) pool (Some leaf) request clean) as [selected|] eqn:Found;
      [|discriminate].
    intros Read. apply read_extent_exact in Read as
      [Same [_ [Source [_ [_ [_ [_ [Hash _]]]]]]]].
    apply lookup_uses_the_selected_page_and_one_exact_entry in Found as
      [Key [Clean [_ [Member _]]]]. subst selected. auto.
  Qed.
  Theorem retained_completion_needs_a_bounded_authenticated_leaf
      cap (p : @page Digest) authenticated pool leaf request clean admitted observed returned :
    complete_read (retain cap p authenticated) pool leaf request clean admitted observed =
    Some returned ->
    authenticated = true /\ length (entries p) <= cap.
  Proof.
    destruct (retain cap p authenticated) as [held|] eqn:Retained;
      [|now destruct leaf].
    intros _. apply retained_page_is_authenticated_and_bounded in Retained as [-> Bound].
    exact Bound.
  Qed.
End ReadCompletion.

(* One admitted leaf, two adjacent whole extents. Crossing to the next
   authenticated leaf or selecting a replacement view needs a fresh lookup. *)
Definition first_range := FileRange 2 3 4 5 0 128.
Definition second_range := FileRange 2 3 4 5 128 128.
Definition next_view := FileRange 3 3 4 5 128 128.
Definition first_ref := Reference first_range (Frame (Address 1 1 1 0 1) 136 128) 41.
Definition second_ref := Reference second_range (Frame (Address 1 1 1 136 2) 136 128) 42.
Definition verified_leaf :=
  retain 2 (Page (select_key 1 7 first_range) [first_ref; second_ref]) true.

Example adjacent_reads_use_one_retained_leaf :
  lookup verified_leaf 1 (Some 7) first_range true = Some first_ref /\
  lookup verified_leaf 1 (Some 7) second_range true = Some second_ref /\
  lookup verified_leaf 1 (Some 7) next_view true = None /\
  lookup verified_leaf 1 (Some 8) second_range true = None.
Proof. repeat split; reflexivity. Qed.

Example oversized_leaf_and_ambiguous_leaf_refuse :
  retain 1 (Page (select_key 1 7 first_range) [first_ref; second_ref]) true = None /\
  lookup (retain 2 (Page (select_key 1 7 first_range) [first_ref; first_ref]) true)
    1 (Some 7) first_range true = None.
Proof. split; reflexivity. Qed.

(* The hosted manifest cache checks the captured source and both selected
   record births. The cached mapping never certifies data bytes. *)
Definition hosted_manifest_hit source view manifest receipt admitted :=
  source && view && manifest && receipt && admitted.

Theorem hosted_manifest_hit_needs_both_births source view manifest receipt admitted :
  hosted_manifest_hit source view manifest receipt admitted = true ->
  manifest = true /\ receipt = true.
Proof. destruct source, view, manifest, receipt, admitted; simpl; intuition discriminate. Qed.

Theorem hosted_manifest_hit_needs_a_fresh_data_proof source view manifest receipt admitted data :
  hosted_manifest_hit source view manifest receipt admitted && data = true -> data = true.
Proof. now rewrite andb_true_iff. Qed.

Print Assumptions hosted_manifest_hit_needs_both_births.
Print Assumptions hosted_manifest_hit_needs_a_fresh_data_proof.
