(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Require ExtentMap ByteRanges SparseTruncate.
Import ListNotations.

(* The recovered file is typed before the checker is called. A missing
   name is not equivalent to a failed read or an omitted observation. *)
Definition clean_byte value b := (b =? 0) || (b =? value).
Definition no_foreign_bytes value (image : option (list nat)) :=
  match image with None => true | Some bytes => forallb (clean_byte value) bytes end.

Theorem no_foreign_exact value image : no_foreign_bytes value image = true <->
  match image with None => True | Some bytes => forall b, In b bytes -> b = 0 \/ b = value end.
Proof.
  destruct image; cbn [no_foreign_bytes]; [|tauto].
  rewrite forallb_forall. unfold clean_byte. setoid_rewrite orb_true_iff.
  setoid_rewrite Nat.eqb_eq. reflexivity.
Qed.

Corollary no_stale_marker value image marker : marker <> 0 -> marker <> value ->
  no_foreign_bytes value (Some image) = true -> ~ In marker image.
Proof. intros Z V Good M. rewrite no_foreign_exact in Good; specialize (Good _ M); tauto. Qed.

(* The acknowledged logical image for 042's one write and in-file
   allocation operation; both punch and keep-size zero read as zeros.
   This is independent of whether the range is allocated or a hole. *)
Definition range_image clears n tail :=
  let original := ByteRanges.write_run 0 n 1 SparseTruncate.empty in
  if clears : bool then ByteRanges.zero_keep (n - tail) tail original else original.
Theorem range_image_size clears n tail : SparseTruncate.eof (range_image clears n tail) = n.
Proof. destruct clears, n; reflexivity. Qed.
Theorem range_image_read clears n tail i : 0 < n -> i < n ->
  SparseTruncate.read (range_image clears n tail) i =
  Some (if clears && ByteRanges.contains (n-tail) tail i then 0 else 1).
Proof.
  intros N I. unfold range_image.
  assert (W : SparseTruncate.read (ByteRanges.write_run 0 n 1 SparseTruncate.empty) i = Some 1).
  { rewrite ByteRanges.write_run_reads by exact N. unfold ByteRanges.contains.
    replace (i <? 0+n) with true by (symmetry; apply Nat.ltb_lt; exact I). reflexivity. }
  destruct clears; [rewrite ByteRanges.zero_keep_reads, W | rewrite W];
    now destruct (ByteRanges.contains (n-tail) tail i).
Qed.

(* A bounded, unacknowledged recovery may choose an initialized old
   zero or a current logical byte at each retained offset. This is a
   permissive cut model, not an assertion that any such mix can occur. *)
Definition recover_bytes clears n tail (current : list bool) :=
  map (fun pick : nat * bool => if snd pick then SparseTruncate.cell (range_image clears n tail) (fst pick) else 0)
    (combine (seq 0 n) current).

Theorem no_foreign_at_cut clears n tail current :
  no_foreign_bytes 1 (Some (recover_bytes clears n tail current)) = true.
Proof.
  rewrite no_foreign_exact. intros b M. unfold recover_bytes in M.
  apply in_map_iff in M as [[i now] [<- M]]. cbn.
  destruct now; [|now left]. apply in_combine_l in M. apply in_seq in M.
  assert (R : SparseTruncate.read (range_image clears n tail) i =
    Some (if clears && ByteRanges.contains (n-tail) tail i then 0 else 1)).
  { apply range_image_read; lia. }
  unfold SparseTruncate.read in R. unfold SparseTruncate.cell.
  rewrite range_image_size in *. assert ((i <? n) = true) by (apply Nat.ltb_lt; lia).
  rewrite H in *. injection R as ->. now destruct (clears && ByteRanges.contains (n-tail) tail i); auto.
Qed.

(* 043--045 permit missing and empty files. For retained nonempty
   files, coverage comes from a carrier's extent observation, never from
   an all-zero scan or the caller's planned size. This checker additionally
   rejects incomplete covers, rather than silently accepting missing spans. *)
Definition non_hole (s : ExtentMap.span) :=
  match ExtentMap.class s with ExtentMap.Hole => false | _ => true end.
Definition covered (evidence : option (nat * list ExtentMap.span)) :=
  match evidence with
  | None | Some (0, _) => true
  | Some (S n, spans) => ExtentMap.tiled 0 (S n) spans && forallb non_hole spans
  end.
Theorem nonempty_covered_exact n spans : covered (Some (S n, spans)) = true <->
  ExtentMap.cover 0 spans (ExtentMap.expand spans) /\
  S n = length (ExtentMap.expand spans) /\
  (forall s, In s spans -> ExtentMap.class s <> ExtentMap.Hole).
Proof.
  cbn [covered]. rewrite andb_true_iff, ExtentMap.tiled_exact, forallb_forall.
  split.
  - intros [[T E] M]. split; [exact T|]. split; [exact E|].
    intros s I H; specialize (M _ I); unfold non_hole in M; rewrite H in M; discriminate.
  - intros [T [E M]]. split; [now split|]. intros s I.
    specialize (M _ I); unfold non_hole; destruct (ExtentMap.class s); congruence.
Qed.

(* A separate byte companion chooses a file/directory fsync boundary before
   owner loss. This demands the full committed image at that boundary, not
   merely a mapped extent or an allowed unacknowledged prefix. *)
Definition durable_dense size (image : option (list nat)) :=
  match image with None => false | Some data => (length data =? size) && forallb (Nat.eqb 255) data end.
Theorem durable_dense_exact size image : durable_dense size image = true <-> image = Some (repeat 255 size).
Proof.
  destruct image as [data|]; cbn [durable_dense]; [|split; discriminate].
  rewrite andb_true_iff, Nat.eqb_eq. split.
  - intros [<- E]. f_equal. induction data as [|b rest IH]; [reflexivity|].
    cbn [forallb] in E. apply andb_true_iff in E as [B R].
    apply Nat.eqb_eq in B. subst b. cbn [length repeat]. f_equal. apply IH. exact R.
  - intros [= ->]. rewrite repeat_length. split; [reflexivity|].
    apply forallb_forall. intros x H; apply repeat_spec in H; subst. reflexivity.
Qed.
