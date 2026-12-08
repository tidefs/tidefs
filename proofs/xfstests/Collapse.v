(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Import ListNotations.

(* Logical relocation, independent of physical allocation and byte values. *)
Definition cut {A} off len (xs:list A) := firstn off xs ++ skipn (off+len) xs.
Theorem cut_length {A} off len (xs:list A) : off+len <= length xs ->
  length (cut off len xs) = length xs-len.
Proof. unfold cut; rewrite length_app, length_firstn, length_skipn; lia. Qed.
Lemma cut_split {A} (a b c:list A) :
  cut (length a) (length b) (a++b++c) = a++c.
Proof.
  unfold cut. rewrite firstn_app, firstn_all, Nat.sub_diag. cbn. rewrite app_nil_r.
  rewrite skipn_app, skipn_app. rewrite !skipn_all2 by lia.
  replace (length a+length b-length a-length b) with 0 by lia; reflexivity.
Qed.
Lemma skip_index {A} n i (xs:list A) : nth_error (skipn n xs) i = nth_error xs (n+i).
Proof. revert xs; induction n as [|n IH]; intros [|x xs]; cbn; auto; now destruct i. Qed.
Theorem cut_source {A} off len i (xs:list A) : off+len <= length xs ->
  nth_error (cut off len xs) i = nth_error xs (if i <? off then i else i+len).
Proof.
  intro H. unfold cut. destruct (Nat.ltb_spec i off).
  - rewrite nth_error_app1 by (rewrite length_firstn; lia).
    rewrite <- (firstn_skipn off xs) at 2. rewrite nth_error_app1; [reflexivity|rewrite length_firstn; lia].
  - rewrite nth_error_app2 by (rewrite length_firstn; lia). rewrite skip_index, length_firstn.
    f_equal; lia.
Qed.

(* The retained inode is re-extended to five 64-KiB units before every case.
   Reserve preserves visible bytes. Punch clears bytes without shifting them.
   Each write uses a different, nonzero byte per (stage, destination cell). *)
Inductive op := Write (off len:nat) | Reserve (off len:nat) | Punch (off len:nat) | Sync.
Record stage := Stage { setup:list op; offset:nat; amount:nat }.
Definition tag generation i := 1 + 5*generation + i.
Definition extend5 (xs:list nat) := firstn 5 (xs ++ repeat 0 5).

(* Re-extending a shortened image cannot resurrect any discarded cell. *)
Lemma regrow_prefix xs kept size : kept <= length xs -> kept <= size ->
  firstn size (firstn kept xs ++ repeat 0 size) =
  firstn kept xs ++ repeat 0 (size-kept).
Proof.
  intros H K. rewrite firstn_app, firstn_all2 by (rewrite length_firstn; lia).
  rewrite length_firstn, Nat.min_l by lia. f_equal.
  remember (size-kept) as n. assert (Bound : n <= size) by lia. clear Heqn H K.
  revert size Bound. induction n; intros [|size] Bound; cbn; try reflexivity; try lia.
  f_equal. apply IHn; lia.
Qed.
Corollary extend5_after_shrink xs kept : kept <= length xs -> kept <= 5 ->
  extend5 (firstn kept xs) = firstn kept xs ++ repeat 0 (5-kept).
Proof. apply regrow_prefix. Qed.
Definition paint (value:nat->nat) off len (xs:list nat) :=
  map (fun i => if (off <=? i) && (i <? off+len) then value i else nth i xs 0) (seq 0 (length xs)).
Definition enact g xs action := match action with
  | Write p n => paint (tag g) p n xs | Punch p n => paint (fun _ => 0) p n xs
  | _ => xs end.
Definition plan := [Stage [] 1 2; Stage [Write 0 5;Sync] 1 2;Stage [Reserve 0 5] 1 2;
  Stage [Write 2 2;Sync] 1 2;Stage [Reserve 2 2] 1 2;Stage [Write 0 2;Sync] 1 2;
  Stage [Write 0 2;Sync;Reserve 2 2] 1 2;Stage [Reserve 0 2] 1 2;
  Stage [Reserve 0 2;Write 2 2;Sync] 1 2;Stage [Write 2 1;Sync] 1 3;
  Stage [Reserve 0 5;Write 0 2;Write 3 2;Sync;Punch 2 1] 1 3;
  Stage [Reserve 0 5;Write 2 1;Sync] 1 3;Stage [Reserve 0 5;Write 0 1;Sync;Write 3 2;Sync] 1 3;
  Stage [Write 0 5;Sync] 0 2].
Fixpoint images g old stages := match stages with [] => [] | s::rest =>
  let prepared := fold_left (enact g) (setup s) (extend5 old) in
  let after := cut (offset s) (amount s) prepared in (prepared,after) :: images (S g) after rest end.
Definition expected := images 0 [] plan.
Lemma plan_bounds : Forall (fun s => 0 < amount s /\ offset s+amount s < 5) plan.
Proof. repeat constructor. Qed.
Lemma last_image : snd (last expected ([],[])) = [68;69;70]. Proof. reflexivity. Qed.
Definition matches {A} (encode:nat->A) (eq:A->A->bool) :=
  fix check (xs:list nat) (ys:list A) := match xs,ys with
    | [],[] => true | x::rest,y::more => eq (encode x) y && check rest more | _,_ => false end.
(* Compare whole encoded cells; no hashes or samples. *)
Theorem matches_exact {A} encode eq (E : forall a b:A, eq a b=true <-> a=b) xs ys :
  matches encode eq xs ys = true <-> ys = map encode xs.
Proof.
  revert ys; induction xs as [|x xs IH]; intros [|y ys]; cbn [matches map];
    try (split; intuition discriminate). rewrite andb_true_iff, E, IH.
  split; [intros [-> ->]; reflexivity|inversion 1; auto].
Qed.

(* The cell model refines aligned cuts of bytes: expanding cells and cutting
   the aligned byte range gives the same visible image as dropping the cells. *)
Definition expand (unit:nat) (cells:list nat) := flat_map (fun t => repeat t unit) cells.
Lemma expand_length u xs : length (expand u xs) = length xs*u.
Proof. unfold expand. induction xs as [|x xs IH]; [reflexivity|].
  cbn [flat_map length Nat.mul]. now rewrite length_app, repeat_length, IH. Qed.
Theorem aligned_cut u a b c : cut (length a*u) (length b*u) (expand u (a++b++c)) = expand u (a++c).
Proof. rewrite <- (expand_length u a), <- (expand_length u b). unfold expand.
  rewrite !flat_map_app; apply cut_split. Qed.
Lemma tags_distinct g h i j : i<5 -> j<5 -> tag g i = tag h j -> g=h /\ i=j.
Proof. unfold tag; lia. Qed.

(* The collapse family runs each case on a retained or fresh inode, with
   or without optional syncs. Its FIEMAP filter merges written and unwritten
   extents. Model logical range
   coverage after a successful collapse, not when dirty pages reach media. *)
Require ExtentMap.

Definition set_kind op was := match op with
  | Write _ _ => ExtentMap.Data
  | Reserve _ _ => ExtentMap.update ExtentMap.Reserve was
  | Punch _ _ => ExtentMap.Hole
  | Sync => was
  end.

Definition enact_kind (cells : list ExtentMap.kind) op :=
  let extent p n := map (fun i =>
    let was := nth i cells ExtentMap.Hole in
    if (p <=? i) && (i <? p+n) then set_kind op was else was)
    (seq 0 (length cells)) in
  match op with
  | Write p n | Reserve p n | Punch p n => extent p n
  | Sync => cells
  end.

Fixpoint map_after_collapses (keep : bool) previous stages := match stages with
  | [] => []
  | s::rest =>
    let earlier := if keep then previous else [] in
    let prepared := fold_left enact_kind (setup s)
      (firstn 5 (earlier ++ repeat ExtentMap.Hole 5)) in
    let after := cut (offset s) (amount s) prepared in
    after :: map_after_collapses keep after rest
  end.

Definition hole_or_extent k := match k with ExtentMap.Hole => ExtentMap.Hole | _ => ExtentMap.Data end.
Definition hole_map cells := map hole_or_extent cells.

Lemma hole_map_cut off len cells :
  hole_map (cut off len cells) = cut off len (hole_map cells).
Proof. unfold hole_map, cut. now rewrite map_app, firstn_map, skipn_map. Qed.

Theorem hole_map_source off len i cells : off+len <= length cells ->
  nth_error (hole_map (cut off len cells)) i =
  option_map hole_or_extent (nth_error cells (if i <? off then i else i+len)).
Proof. intros H. unfold hole_map. now rewrite nth_error_map, cut_source. Qed.

Definition observed_maps keep := map hole_map (map_after_collapses keep [] plan).

Definition range_edit op := match op with Sync => false | _ => true end.

(* The logical result is unchanged by removing sync checkpoints. This does
   not predict what a map of still-dirty pages will report on any carrier. *)
Theorem collapse_ignores_sync g cells kinds ops :
  fold_left (enact g) (filter range_edit ops) cells = fold_left (enact g) ops cells /\
  fold_left enact_kind (filter range_edit ops) kinds = fold_left enact_kind ops kinds.
Proof.
  revert cells kinds. induction ops as [|op ops IH]; intros cells kinds;
    [split; reflexivity|].
  destruct op; cbn [filter range_edit fold_left]; apply IH.
Qed.

Local Abbreviation H := ExtentMap.Hole.
Local Abbreviation E := ExtentMap.Data.

(* Normalize each reported run to 64 KiB cells. The completely vacant first
   case has no FIEMAP runs; its three holes follow from the known EOF. *)
Example pinned_retained_collapse_maps : observed_maps true =
  [[H;H;H]; [E;E;E]; [E;E;E]; [E;E;H]; [E;E;H]; [E;H;H]; [E;E;H];
   [E;H;H]; [E;E;H]; [E;H]; [E;E]; [E;E]; [E;E]; [E;E;E]].
Proof. reflexivity. Qed.

Example pinned_fresh_collapse_maps : observed_maps false =
  [[H;H;H]; [E;E;E]; [E;E;E]; [H;E;H]; [H;E;H]; [E;H;H]; [E;E;H];
   [E;H;H]; [E;E;H]; [H;H]; [E;E]; [E;E]; [E;E]; [E;E;E]].
Proof. reflexivity. Qed.
