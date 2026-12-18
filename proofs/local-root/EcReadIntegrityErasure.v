(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Import ListNotations.

(* Receipt authority and unique shard indices are checked before using the
   stripe. The model assumes correct classification of member errors and
   correct report of the whole reconstructed payload's digest. *)
Inductive observation := Verified | Unavailable | BodyChecksumError | MemberReadError | Fatal.

Definition usable obs :=
  match obs with Verified => true | _ => false end.

Definition allowed ordinary obs :=
  match obs with
  | BodyChecksumError | MemberReadError => ordinary
  | Fatal => false
  | _ => true
  end.

Definition permits_read ordinary k stripe digest_matches :=
  forallb (allowed ordinary) stripe && (k <=? length (filter usable stripe))
  && digest_matches.

Theorem ordinary_ignores_only_unusable_body_checksum k before after :
  permits_read true k (before ++ BodyChecksumError :: after)
  = permits_read true k (before ++ Unavailable :: after).
Proof. unfold permits_read. now repeat rewrite forallb_app, filter_app. Qed.

Theorem strict_or_repair_does_not_skip_checksum_error k before after digest_matches :
  permits_read false k (before ++ BodyChecksumError :: after) digest_matches = false.
Proof. unfold permits_read. rewrite forallb_app. simpl. now destruct (forallb (allowed false) before). Qed.

Theorem accepted_read_requires_verified_inputs k stripe digest_matches :
  permits_read true k stripe digest_matches = true ->
  k <= length (filter usable stripe) /\ digest_matches = true.
Proof.
  unfold permits_read. rewrite !andb_true_iff. intros [[_ Count] Digest].
  now apply Nat.leb_le in Count.
Qed.

(* The nat identifies the entire receipt, not just its generation. Lists
   are target observations from two separate reads. The abstraction assumes
   that roster, target indices, and record identities were verified. *)
Definition complete_receipts receipt (copies : list (option nat)) :=
  match copies with
  | [Some a; Some b; Some c] =>
      (a =? receipt) && (b =? receipt) && (c =? receipt)
  | _ => false
  end.

Definition mounted_body_read eligible receipt before after stripe digest_matches frame_matches :=
  eligible && complete_receipts receipt before && complete_receipts receipt after
  && (length stripe =? 3)
  && forallb (fun obs => match obs with Verified | BodyChecksumError => true | _ => false end) stripe
  && permits_read true 2 stripe digest_matches && frame_matches.

Theorem complete_receipts_exact receipt copies :
  complete_receipts receipt copies = true -> copies = repeat (Some receipt) 3.
Proof.
  destruct copies as [|[a|] [|[b|] [|[c|] [|x xs]]]]; simpl; try discriminate.
  rewrite !andb_true_iff, !Nat.eqb_eq. intros [[-> ->] ->]. reflexivity.
Qed.

Theorem mounted_body_read_requires_authority_and_exact_payload
    eligible receipt before after stripe digest_matches frame_matches :
  mounted_body_read eligible receipt before after stripe digest_matches frame_matches = true ->
  eligible = true /\ before = repeat (Some receipt) 3 /\ after = before /\
  2 <= length (filter usable stripe) /\ digest_matches = true /\ frame_matches = true.
Proof.
  unfold mounted_body_read. rewrite !andb_true_iff.
  intros [[[[[[Eligible Before] After] _] _] Read] Frame].
  apply complete_receipts_exact in Before, After.
  apply accepted_read_requires_verified_inputs in Read as [Count Digest].
  subst. now repeat split.
Qed.

Theorem mounted_body_read_recovers_without_satisfying_strict_read receipt :
  let copies := repeat (Some receipt) 3 in
  mounted_body_read true receipt copies copies [BodyChecksumError; Verified; Verified] true true = true
  /\ permits_read false 2 [BodyChecksumError; Verified; Verified] true = false.
Proof. cbn. unfold mounted_body_read, complete_receipts. now rewrite Nat.eqb_refl. Qed.

Theorem mounted_body_read_refuses_two_errors_or_fatal receipt :
  let copies := repeat (Some receipt) 3 in
  mounted_body_read true receipt copies copies [BodyChecksumError; Verified; BodyChecksumError] true true = false
  /\ mounted_body_read true receipt copies copies [Fatal; Verified; Verified] true true = false.
Proof. cbn. unfold mounted_body_read, complete_receipts. now rewrite Nat.eqb_refl. Qed.

Theorem mounted_body_read_refuses_absent_authority_or_body receipt :
  let copies := repeat (Some receipt) 3 in
  mounted_body_read true receipt copies [Some receipt; None; Some receipt]
    [BodyChecksumError; Verified; Verified] true true = false
  /\ mounted_body_read true receipt copies copies [Unavailable; Verified; Verified] true true = false.
Proof. cbn. unfold mounted_body_read, complete_receipts. now rewrite Nat.eqb_refl. Qed.

(* Moving a strict read off-owner does not change its acceptance rule.
   [same_owner] includes a live pin for every captured location. *)
Definition detached_strict_read same_owner receipt before after stripe digest_matches :=
  same_owner && complete_receipts receipt before && complete_receipts receipt after
  && (length stripe =? 3) && forallb usable stripe && digest_matches.

Theorem detached_strict_preserves_all_evidence same_owner receipt before after stripe digest_matches :
  detached_strict_read same_owner receipt before after stripe digest_matches = true ->
  same_owner = true /\ before = repeat (Some receipt) 3 /\ after = before /\
  length stripe = 3 /\ (forall obs, In obs stripe -> obs = Verified) /\ digest_matches = true.
Proof.
  unfold detached_strict_read. rewrite !andb_true_iff.
  intros [[[[[Owner Before] After] Width] Bodies] Digest].
  apply complete_receipts_exact in Before, After. apply Nat.eqb_eq in Width.
  rewrite Before, After. clear Before After.
  split; [exact Owner|]. split; [reflexivity|]. split; [reflexivity|].
  split; [exact Width|]. split; [|exact Digest].
  intros obs InStripe. apply (proj1 (forallb_forall usable _) Bodies) in InStripe.
  now destruct obs.
Qed.

Print Assumptions detached_strict_preserves_all_evidence.
Print Assumptions ordinary_ignores_only_unusable_body_checksum.
Print Assumptions strict_or_repair_does_not_skip_checksum_error.
Print Assumptions accepted_read_requires_verified_inputs.
Print Assumptions complete_receipts_exact.
Print Assumptions mounted_body_read_requires_authority_and_exact_payload.
Print Assumptions mounted_body_read_recovers_without_satisfying_strict_read.
Print Assumptions mounted_body_read_refuses_two_errors_or_fatal.
Print Assumptions mounted_body_read_refuses_absent_authority_or_body.

(* Each flag is the comparison of one reconstructed shard to the digest
   at its predecessor receipt index. Serving does not spend this work. *)
Definition permits_repair k stripe digest_matches rebuilt_matches :=
  permits_read false k stripe digest_matches && forallb (fun match_ => match_) rebuilt_matches.

Theorem repair_requires_each_rebuilt_shard_match k stripe payload_digest rebuilt_matches :
  permits_repair k stripe payload_digest rebuilt_matches = true ->
  forall matched, In matched rebuilt_matches -> matched = true.
Proof.
  unfold permits_repair. intros Allowed matched Present.
  apply andb_true_iff in Allowed as [_ Agree].
  exact (proj1 (forallb_forall _ _) Agree matched Present).
Qed.

Example logical_payload_match_does_not_authorize_divergent_parity :
  permits_read true 2 [Verified; Verified; Unavailable] true = true /\
  permits_repair 2 [Verified; Verified; Unavailable] true [false] = false.
Proof. split; reflexivity. Qed.

Print Assumptions repair_requires_each_rebuilt_shard_match.

(* The raw observer has verified the indexed header, footer, and payload
   checksum before it recognizes the all-zero trailer. Malformed nonzero
   trailers and bad framing keep their original fatal disposition. *)
Definition classify_raw_trailer indexed_header footer unwritten :=
  if indexed_header && footer && unwritten then BodyChecksumError else Fatal.

Theorem an_unwritten_trailer_can_only_be_ignored_with_exact_framing header footer zero :
  classify_raw_trailer header footer zero = BodyChecksumError ->
  header = true /\ footer = true /\ zero = true.
Proof. unfold classify_raw_trailer. now destruct header, footer, zero. Qed.

Example ordinary_reconstruction_does_not_authorize_repair_of_torn_trailer :
  let stripe := [classify_raw_trailer true true true; Verified; Verified] in
  permits_read true 2 stripe true = true /\ permits_repair 2 stripe true [true] = false.
Proof. split; reflexivity. Qed.

Print Assumptions an_unwritten_trailer_can_only_be_ignored_with_exact_framing.

(* An unreadable indexed shard on a direct raw member is an erasure only
   when serving ordinary noncanonical data. The implementation establishes
   the live index, member identity, and media-error class before this rule.
   No bytes are available from the failed read itself. *)
Definition classify_member_io indexed_direct_raw same_member media_eio :=
  if indexed_direct_raw && same_member && media_eio then MemberReadError else Fatal.

Theorem classified_member_io_requires_exact_read indexed same_member media_eio :
  classify_member_io indexed same_member media_eio = MemberReadError ->
  indexed = true /\ same_member = true /\ media_eio = true.
Proof. unfold classify_member_io. now destruct indexed, same_member, media_eio. Qed.

Theorem ordinary_member_error_uses_only_survivors k before after digest_matches :
  permits_read true k (before ++ MemberReadError :: after) digest_matches =
  permits_read true k (before ++ Unavailable :: after) digest_matches.
Proof. unfold permits_read. now repeat rewrite forallb_app, filter_app. Qed.

Theorem strict_refuses_member_error k before after digest_matches :
  permits_read false k (before ++ MemberReadError :: after) digest_matches = false.
Proof. unfold permits_read. rewrite forallb_app. simpl. now destruct (forallb (allowed false) before). Qed.

Example two_failed_reads_cannot_serve_a_two_data_shard_stripe :
  permits_read true 2 [MemberReadError; MemberReadError; Verified] true = false.
Proof. reflexivity. Qed.

Print Assumptions classified_member_io_requires_exact_read.
Print Assumptions ordinary_member_error_uses_only_survivors.
Print Assumptions strict_refuses_member_error.

(* On the mounted path, an indexed body that failed its checksum is
   admitted only if the rebuilt shard satisfies that same record's
   retained framing and integrity witnesses. This check is not repair. *)
Definition mounted_verified_body_read eligible receipt before after stripe
    digest_matches frame_matches rebuilt_record_matches :=
  mounted_body_read eligible receipt before after stripe digest_matches frame_matches
    && rebuilt_record_matches.

Theorem mounted_verified_body_refuses_inexact_rebuilt_record
    eligible receipt before after stripe digest_matches frame_matches :
  mounted_verified_body_read eligible receipt before after stripe
    digest_matches frame_matches false = false.
Proof. unfold mounted_verified_body_read. now rewrite andb_false_r. Qed.

Theorem mounted_verified_body_keeps_current_authority
    eligible receipt before after stripe digest_matches frame_matches rebuilt_record_matches :
  mounted_verified_body_read eligible receipt before after stripe
    digest_matches frame_matches rebuilt_record_matches = true ->
  eligible = true /\ before = repeat (Some receipt) 3 /\ after = before /\
  2 <= length (filter usable stripe) /\ digest_matches = true /\ frame_matches = true /\
  rebuilt_record_matches = true.
Proof.
  unfold mounted_verified_body_read. rewrite andb_true_iff. intros [Read Record].
  apply mounted_body_read_requires_authority_and_exact_payload in Read.
  tauto.
Qed.

Print Assumptions mounted_verified_body_keeps_current_authority.


Theorem mounted_refuses_a_member_read_error receipt :
  let copies := repeat (Some receipt) 3 in
  mounted_body_read true receipt copies copies [MemberReadError; Verified; Verified] true true = false.
Proof. cbn. unfold mounted_body_read, complete_receipts. now rewrite Nat.eqb_refl. Qed.

(* The cold-mount exception starts at the selected canonical filesystem,
   after strict metadata and manifest authentication. The input list is
   the set of regular file chunks authenticated by that selected root;
   a per-chunk true result means the mounted verifier accepted that exact
   frame. Other content is checked by the strict path. None of these
   observations grants protection verification or mutation rights. *)
Definition cold_body_mount readonly settled selected_metadata_exact other_content_exact
    (selected_file_checks : list bool) :=
  readonly && settled && selected_metadata_exact && other_content_exact
  && forallb (fun verified => verified) selected_file_checks.

Theorem cold_body_mount_requires_exact_selected_state
    readonly settled metadata other chunks :
  cold_body_mount readonly settled metadata other chunks = true ->
  readonly = true /\ settled = true /\ metadata = true /\ other = true
  /\ Forall (fun verified => verified = true) chunks.
Proof.
  unfold cold_body_mount. rewrite !andb_true_iff.
  intros [[[[Readonly Settled] Metadata] Other] Every].
  repeat split; try assumption.
  apply Forall_forall. intros x InChunk.
  exact (proj1 (forallb_forall (fun b : bool => b) chunks) Every x InChunk).
Qed.

Theorem cold_body_mount_refuses_bad_selected_file before after :
  cold_body_mount true true true true (before ++ false :: after) = false.
Proof.
  unfold cold_body_mount. simpl. rewrite forallb_app. simpl.
  now destruct (forallb (fun verified => verified) before).
Qed.

Theorem cold_body_mount_refuses_missing_metadata_or_writable other chunks :
  cold_body_mount true true false other chunks = false
  /\ cold_body_mount false true true other chunks = false.
Proof. now split. Qed.

Theorem cold_body_mount_accepts_exact_body_not_full_protection receipt :
  let copies := repeat (Some receipt) 3 in
  let stripe := [BodyChecksumError; Verified; Verified] in
  cold_body_mount true true true true
    [mounted_verified_body_read true receipt copies copies stripe true true true] = true
  /\ permits_read false 2 stripe true = false.
Proof.
  cbn. unfold mounted_verified_body_read, mounted_body_read, complete_receipts.
  now rewrite Nat.eqb_refl.
Qed.

Print Assumptions cold_body_mount_requires_exact_selected_state.
Print Assumptions cold_body_mount_accepts_exact_body_not_full_protection.
