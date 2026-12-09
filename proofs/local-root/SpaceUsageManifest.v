(* Only manifest membership is modelled. Records are written before the
   manifest is published; the byte encoding, store I/O, and barrier are trusted. *)
From Stdlib Require Import Lists.List.
Import ListNotations.
Section Manifest.
Variable id : Type.
Definition members_after (prior dirty : list id) (x : id) : Prop :=
  In x prior \/ In x dirty.
Theorem successful_flush_keeps_clean_siblings prior dirty x :
  In x prior -> members_after prior dirty x.
Proof. now left. Qed.
Theorem membership_unchanged_iff_no_new_id prior dirty :
  (forall x, members_after prior dirty x <-> In x prior) <-> incl dirty prior.
Proof.
  split.
  - intros H x Hx. apply (proj1 (H x)); now right.
  - intros H x; split; [intros [Hx | Hx]; auto | now left].
Qed.
End Manifest.

(* The writer copies the old listing, inserting a separator only when a
   nonempty listing lacks its final newline. Each addition is 32 digits;
   adjacent additions need a newline. No additions means no record write.
   The listing parser and upper bound on physical framing are trusted. *)
From Stdlib Require Import Arith.PeanoNat Lia.
Definition listing_append_bytes (additions : nat) (needs_separator : bool) : nat :=
  32 * additions + (additions - 1) + (if needs_separator then 1 else 0).
Definition rewrite_payload_bytes (prior additions : nat) (needs_separator : bool) : nat :=
  match additions with
  | 0 => 0
  | S _ => prior + listing_append_bytes additions needs_separator
  end.
Definition manifest_charge (overhead payload : nat) : nat :=
  match payload with 0 => 0 | S _ => overhead + payload end.

Theorem no_new_member_writes_no_manifest overhead prior separator :
  manifest_charge overhead (rewrite_payload_bytes prior 0 separator) = 0.
Proof. reflexivity. Qed.

Theorem manifest_quote_covers_complete_rewrite remaining other overhead prior additions separator :
  other + manifest_charge overhead (rewrite_payload_bytes prior (S additions) separator) <= remaining ->
  other + overhead + prior + listing_append_bytes (S additions) separator <= remaining.
Proof.
  cbn [rewrite_payload_bytes].
  assert (positive : 0 < prior + listing_append_bytes (S additions) separator).
  { unfold listing_append_bytes; destruct separator; lia. }
  destruct (prior + listing_append_bytes (S additions) separator) eqn:length;
    cbn [manifest_charge] in *; lia.
Qed.

Theorem too_small_for_full_manifest_is_not_admitted remaining other overhead prior additions separator :
  remaining < other + overhead + prior + listing_append_bytes (S additions) separator ->
  ~ other + manifest_charge overhead (rewrite_payload_bytes prior (S additions) separator) <= remaining.
Proof. intros H admitted; apply manifest_quote_covers_complete_rewrite in admitted; lia. Qed.

Print Assumptions no_new_member_writes_no_manifest.
Print Assumptions manifest_quote_covers_complete_rewrite.
Print Assumptions too_small_for_full_manifest_is_not_admitted.
