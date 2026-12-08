(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Require CrashRanges ExtentMap ByteRanges SparseTruncate.
Import ListNotations.

(* The pinned extent count is weaker than a dense map: a positive
   non-hole span is sufficient, and a sparse tail is not a failure. The
   checker additionally requires a complete logical map as evidence. *)
Definition contains_extent size spans :=
  ExtentMap.tiled 0 size spans && existsb CrashRanges.non_hole spans.
Theorem contains_extent_exact size spans : contains_extent size spans = true <->
  ExtentMap.cover 0 spans (ExtentMap.expand spans) /\
  size = length (ExtentMap.expand spans) /\
  (exists s, In s spans /\ ExtentMap.class s <> ExtentMap.Hole).
Proof.
  unfold contains_extent. rewrite andb_true_iff, ExtentMap.tiled_exact, existsb_exists.
  split.
  - intros [[T E] [s [I N]]]. split; [exact T|]. split; [exact E|].
    exists s; split; [exact I|]. intros H; unfold CrashRanges.non_hole in N; rewrite H in N; discriminate.
  - intros [T [E [s [I N]]]]. split; [now split|]. exists s. split; [exact I|].
    unfold CrashRanges.non_hole; destruct (ExtentMap.class s); congruence.
Qed.

Definition optional_extent evidence :=
  match evidence with None | Some (0, _) => true | Some (S n, xs) => contains_extent (S n) xs end.
Definition required_extent size evidence :=
  match evidence with None => false | Some (n, xs) => (n =? size) && contains_extent n xs end.
Theorem required_extent_exact size evidence : required_extent size evidence = true <->
  exists xs, evidence = Some (size, xs) /\ contains_extent size xs = true.
Proof.
  destruct evidence as [[n xs]|]; cbn [required_extent].
  - rewrite andb_true_iff, Nat.eqb_eq. split.
    + intros [-> K]; now exists xs.
    + intros [ys [E K]]; inversion E; now subst.
  - split; [discriminate|intros [xs [E _]]; discriminate].
Qed.

Definition grown prefix size := SparseTruncate.resize true size
  (ByteRanges.write_run 0 prefix 255 SparseTruncate.empty).
Theorem grown_image prefix size i : 0 < prefix -> prefix <= size ->
  SparseTruncate.read (grown prefix size) i =
  if i <? size then Some (if i <? prefix then 255 else 0) else None.
Proof.
  intros P S. unfold grown. assert (L : SparseTruncate.eof
    (ByteRanges.write_run 0 prefix 255 SparseTruncate.empty) = prefix).
  { now destruct prefix. }
  destruct (i <? size) eqn:B.
  - apply Nat.ltb_lt in B. destruct (i <? prefix) eqn:I.
    + apply Nat.ltb_lt in I. rewrite SparseTruncate.resize_preserves_prefix by lia.
      rewrite ByteRanges.write_run_reads by exact P. unfold ByteRanges.contains.
      replace (i <? 0 + prefix) with true by (symmetry; apply Nat.ltb_lt; exact I).
      reflexivity.
    + apply SparseTruncate.resize_zeroes_growth; [apply Nat.ltb_ge in I; lia|exact B].
  - apply SparseTruncate.read_eof. rewrite SparseTruncate.resize_eof. now apply Nat.ltb_ge.
Qed.

(* One already durable parent, one immutable live batch, no concurrent
   mutations. A file receipt makes its own binding and image durable;
   a volume receipt covers all names in the batch. The model makes no
   claim about independent commits of unsynced names. *)
Definition snapshot := nat -> option SparseTruncate.file.
Inductive scope := FileOnly (index : nat) | Volume.
Definition checkpoint (ok : bool) (what : scope) (live durable : snapshot) : snapshot :=
  if ok then match what with
    | FileOnly k => fun i => if k =? i then live i else durable i
    | Volume => live
  end else durable.
Definition after_files (indices : list nat) live durable :=
  fold_left (fun previous index => checkpoint true (FileOnly index) live previous) indices durable.

Theorem failed_checkpoint what live durable : checkpoint false what live durable = durable.
Proof. reflexivity. Qed.
Theorem volume_ack_covers_batch live durable : checkpoint true Volume live durable = live.
Proof. reflexivity. Qed.
Theorem file_ack_local k i live durable : checkpoint true (FileOnly k) live durable i =
  if k =? i then live i else durable i.
Proof. reflexivity. Qed.
Theorem file_receipts_cover_batch ks live durable i :
  after_files ks live durable i = if in_dec Nat.eq_dec i ks then live i else durable i.
Proof.
  unfold after_files. revert durable. induction ks as [|k ks IH]; intros durable; cbn [fold_left].
  - reflexivity.
  - rewrite IH, file_ack_local. destruct (in_dec Nat.eq_dec i ks) as [Y|N];
      destruct (in_dec Nat.eq_dec i (k::ks)) as [Z|W]; try reflexivity.
    + exfalso; apply W; now right.
    + destruct Z as [Z|Z]; [subst; now rewrite Nat.eqb_refl|contradiction].
    + destruct (k =? i) eqn:E; [apply Nat.eqb_eq in E; exfalso; apply W; now left|reflexivity].
Qed.

(* A kernel return of zero does not by itself establish delivery to the
   owner. Model a durable receipt only when the real barrier ran and
   succeeded. This does not model Linux's errno or async writeback policy. *)
Definition volume_receipt delivered ok := delivered && ok.
Definition after_kernel_sync delivered ok := checkpoint (volume_receipt delivered ok) Volume.

Theorem kernel_sync_receipt_exact delivered ok : volume_receipt delivered ok = true <->
  delivered = true /\ ok = true.
Proof. apply andb_true_iff. Qed.

Theorem kernel_sync_missing_delivery live durable :
  after_kernel_sync false true live durable = durable.
Proof. reflexivity. Qed.

Theorem kernel_sync_missing_name live durable i f :
  durable i = None -> live i = Some f ->
  after_kernel_sync false true live durable i <> live i.
Proof. intros D L. rewrite kernel_sync_missing_delivery, D, L; discriminate. Qed.

Theorem kernel_sync_confirmed live durable : after_kernel_sync true true live durable = live.
Proof. reflexivity. Qed.

Definition pattern_bytes prefix start bytes :=
  let fix scan i bytes := match bytes with
    | [] => true
    | b :: rest => (b =? if i <? prefix then 255 else 0) && scan (S i) rest
    end in scan start bytes.
Theorem pattern_bytes_exact prefix start bytes : pattern_bytes prefix start bytes = true <->
  forall j b, nth_error bytes j = Some b -> b = if start+j <? prefix then 255 else 0.
Proof.
  revert start. induction bytes as [|x xs IH]; intros start; cbn [pattern_bytes].
  - split; [intros _ [|j] b H; discriminate|reflexivity].
  - change (((x =? if start <? prefix then 255 else 0) && pattern_bytes prefix (S start) xs) = true <-> forall j b, nth_error (x::xs) j = Some b -> b = if start+j <? prefix then 255 else 0).
    rewrite andb_true_iff, Nat.eqb_eq, IH. split.
    + intros [B R] [|j] b H; cbn in H.
      * injection H as <-. now rewrite Nat.add_0_r.
      * replace (start+S j) with (S start+j) by lia. now apply R.
    + intros H. split.
      * rewrite <- (Nat.add_0_r start) at 1. apply (H 0 x). reflexivity.
      * intros j b B. replace (S start+j) with (start+S j) by lia. now apply (H (S j)).
Qed.

Corollary pattern_chunk_matches_image prefix size start bytes j b :
  0 < prefix -> prefix <= size -> start + length bytes <= size ->
  pattern_bytes prefix start bytes = true -> nth_error bytes j = Some b ->
  SparseTruncate.read (grown prefix size) (start+j) = Some b.
Proof.
  intros P S L Scan B. apply pattern_bytes_exact with (j:=j) (b:=b) in Scan; [|exact B].
  assert (J : j < length bytes) by (apply nth_error_Some; congruence).
  rewrite grown_image by assumption.
  replace (start+j <? size) with true by (symmetry; apply Nat.ltb_lt; lia).
  now rewrite <- Scan.
Qed.

(* One Linux INIT reply. Only the matching major and a complete extended
   request may offer the high-word sync bit. A filesystem must opt in;
   preserving the low-word flags does not require opting in. *)
Definition syncfs_offer same_major init_ext complete high_bit :=
  same_major && init_ext && complete && high_bit.
Definition syncfs_reply offered requested := offered && requested.

Theorem syncfs_reply_exact same_major init_ext complete high_bit requested :
  syncfs_reply (syncfs_offer same_major init_ext complete high_bit) requested = true <->
  same_major = true /\ init_ext = true /\ complete = true /\ high_bit = true /\ requested = true.
Proof. unfold syncfs_reply, syncfs_offer. rewrite !andb_true_iff. tauto. Qed.

Definition linux_syncfs_admitted caller_allowed negotiated is_syncfs :=
  caller_allowed || (negotiated && is_syncfs).

Theorem syncfs_only_adds_its_kernel_operation caller_allowed negotiated is_syncfs :
  linux_syncfs_admitted caller_allowed negotiated is_syncfs = true <->
  caller_allowed = true \/ (negotiated = true /\ is_syncfs = true).
Proof. unfold linux_syncfs_admitted. now rewrite orb_true_iff, andb_true_iff. Qed.

Theorem negotiated_syncfs_not_a_durable_receipt live durable :
  after_kernel_sync false true live durable = durable.
Proof. exact (kernel_sync_missing_delivery live durable). Qed.
