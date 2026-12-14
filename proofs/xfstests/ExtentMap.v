(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Import ListNotations.

(* The single-file defrag receipt reports map entries, not inode existence
   or physical movement. Admission and target checks precede the receipt. *)
Definition single_file_defrag (writable present : bool) (counts : option (nat * nat)) :=
  if writable && present then
    let '(before, after) := match counts with Some measured => measured | None => (0, 0) end in
    Some (before, after, if after <? before then 1 else 0)
  else None.

Theorem defrag_existing_file_without_map_is_unchanged :
  single_file_defrag true true None = Some (0, 0, 0).
Proof. reflexivity. Qed.

Theorem defrag_counts_only_reduced_maps before after :
  (single_file_defrag true true (Some (before, after)) = Some (before, after, 1))
  <-> after < before.
Proof.
  unfold single_file_defrag; cbn [andb].
  destruct (after <? before) eqn:Reduced.
  - apply Nat.ltb_lt in Reduced. tauto.
  - apply Nat.ltb_ge in Reduced. split; [discriminate | lia].
Qed.

Theorem defrag_missing_or_refused_has_no_receipt writable present counts :
  writable = false \/ present = false -> single_file_defrag writable present counts = None.
Proof. intros [-> | ->]; [reflexivity | now destruct writable]. Qed.

Print Assumptions defrag_existing_file_without_map_is_unchanged.
Print Assumptions defrag_counts_only_reduced_maps.
Print Assumptions defrag_missing_or_refused_has_no_receipt.

(* The checked directory walk yields pages of regular-file inode IDs.
   Symlinks and entries outside the selected tree do not supply a page. *)
Definition recursive_defrag_targets (pages : list (list nat)) :=
  nodup Nat.eq_dec (concat pages).

Theorem recursive_defrag_visits_each_selected_file_once pages :
  NoDup (recursive_defrag_targets pages) /\
  forall inode, In inode (recursive_defrag_targets pages) <-> In inode (concat pages).
Proof. unfold recursive_defrag_targets. split; [apply NoDup_nodup | apply nodup_In]. Qed.

Print Assumptions recursive_defrag_visits_each_selected_file_once.

(* Linux checks the kind of the held object before opening it for I/O.
   An ioctl carries the identity of that descriptor, not a second lookup. *)
Inductive defrag_target_kind := RegularTarget | DirectoryTarget | OtherTarget.

Definition defrag_kind_admitted recursive target :=
  match recursive, target with
  | false, RegularTarget | true, DirectoryTarget => true
  | _, _ => false
  end.

Definition defrag_target (recursive : bool) kind (held requested : nat) :=
  if defrag_kind_admitted recursive kind && (held =? requested) then Some held
  else None.

Theorem defrag_other_target_refused recursive held requested :
  defrag_target recursive OtherTarget held requested = None.
Proof. now destruct recursive. Qed.

Theorem defrag_reply_uses_the_open_inode recursive kind held requested accepted :
  defrag_target recursive kind held requested = Some accepted ->
  accepted = held /\ held = requested.
Proof.
  unfold defrag_target. destruct (defrag_kind_admitted recursive kind); cbn;
    [| discriminate].
  destruct (Nat.eqb_spec held requested); [congruence || intuition congruence | discriminate].
Qed.

Print Assumptions defrag_other_target_refused.
Print Assumptions defrag_reply_uses_the_open_inode.

(* The pinned generic/009 FIEMAP profile, not a POSIX allocation rule. The
   source and physical address of a run do not affect its logical coverage. *)
Inductive kind := Hole | Unwritten | Data.
Definition kind_eq : forall x y : kind, {x=y}+{x<>y}.
Proof. decide equality. Defined.
Record span := Span { start : nat; width : nat; class : kind }.
Fixpoint tiled cursor limit spans := match spans with
  | [] => cursor =? limit
  | s::rest => (start s =? cursor) && (0 <? width s) &&
               tiled (cursor+width s) limit rest end.
Definition expand (spans : list span) := flat_map (fun s => repeat (class s) (width s)) spans.
Definition accepts expected spans := tiled 0 (length expected) spans &&
  if list_eq_dec kind_eq (expand spans) expected then true else false.
Inductive cover : nat -> list span -> list kind -> Prop :=
  | Empty p : cover p [] []
  | Run p n k ss cells : 0<n -> cover (p+n) ss cells ->
       cover p (Span p n k :: ss) (repeat k n ++ cells).
Lemma tiled_exact p lim ss : tiled p lim ss = true <->
  cover p ss (expand ss) /\ lim = p+length (expand ss).
Proof.
  revert p. induction ss as [|[q n k] ss IH]; intros p; cbn [tiled expand flat_map start width class].
  - rewrite Nat.eqb_eq; simpl. split; intros; [subst; split; [constructor|lia]|lia].
  - rewrite !andb_true_iff, Nat.eqb_eq, Nat.ltb_lt, IH. cbn [expand flat_map class].
    rewrite length_app, repeat_length; fold (expand ss). split.
    + intros [[-> Pos] [C L]]. split; [constructor; auto|lia].
    + intros [C L]. inversion C; subst. repeat split; auto; try lia.
      match goal with H : repeat _ _ ++ _ = repeat _ _ ++ _ |- _ => apply app_inv_head in H; subst; auto end.
Qed.
Lemma cover_expand p ss cells : cover p ss cells -> expand ss = cells.
Proof. induction 1; [reflexivity|]. change (repeat k n ++ expand ss = repeat k n ++ cells). now rewrite IHcover. Qed.
Theorem accepts_exact cells ss : accepts cells ss = true <-> cover 0 ss cells.
Proof.
  unfold accepts. rewrite andb_true_iff, tiled_exact.
  destruct (list_eq_dec kind_eq (expand ss) cells) as [<-|N]; cbn.
  - tauto.
  - split; [intuition discriminate|intro C; apply cover_expand in C; congruence].
Qed.
(* Splitting one reported extent without changing any label is harmless. *)
Lemma split_span p a b k rest xs : 0<a -> 0<b ->
  cover p (Span p (a+b) k :: rest) xs <->
  cover p (Span p a k :: Span (p+a) b k :: rest) xs.
Proof.
  intros A B. split; intros C; inversion C; subst.
  - rewrite repeat_app, <-app_assoc. constructor; auto. constructor; auto.
    replace (p+a+b) with (p+(a+b)) by lia; assumption.
  - match goal with H : cover _ (_::_) _ |- _ => inversion H; subst end.
    rewrite app_assoc, <-repeat_app. constructor; [lia|].
    replace (p+(a+b)) with (p+a+b) by lia; assumption.
Qed.

(* Five 64 KiB cells cover the 320 KiB file in cases 1..16. Reserve leaves
   written data alone, unlike zero. Fsync changes no logical cell here. *)
Inductive action := Write | Reserve | Zero.
Definition update how was := match how with
  | Write => Data | Zero => Unwritten | Reserve => match was with Hole => Unwritten | _ => was end end.
Definition edit := (action*nat*nat)%type.
Definition apply_edit (state : nat -> kind) (e : edit) i := let '(how,p,n) := e in
  if (p <=? i) && (i <? p+n) then update how (state i) else state i.
Definition vacant (_ : nat) := Hole.
Definition edits : list (list edit) :=
  [[(Zero,1,2)]; [(Write,0,5);(Zero,1,2)]; [(Reserve,0,5);(Zero,1,2)];
   [(Write,2,2);(Zero,1,2)]; [(Reserve,2,2);(Zero,1,2)]; [(Write,0,2);(Zero,1,2)];
   [(Write,0,2);(Reserve,2,2);(Zero,1,2)]; [(Reserve,0,2);(Zero,1,2)];
   [(Reserve,0,2);(Write,2,2);(Zero,1,2)]; [(Write,2,1);(Zero,1,3)];
   [(Reserve,0,5);(Write,0,2);(Write,3,2);(Zero,2,1);(Zero,1,3)];
   [(Reserve,0,5);(Write,2,1);(Zero,1,3)]; [(Reserve,0,5);(Write,0,1);(Write,3,2);(Zero,1,3)];
   [(Write,0,5);(Zero,3,2)]; [(Write,0,5);(Zero,0,2)]; [(Write,0,5);(Zero,0,2)]].
Fixpoint sequence keep pos old cases := match cases with [] => [] | ops::rest =>
  let before := if keep && negb (pos =? 14) then old else vacant in
  let after := fold_left apply_edit ops before in
  map after [0;1;2;3;4] :: sequence keep (S pos) after rest end.
Definition phase keep := sequence keep 1 vacant edits.
Definition row := [phase false;phase false;phase true;phase true].
Lemma phase_count keep : length (phase keep) = 16. Proof. destruct keep; reflexivity. Qed.
Lemma reservation_preserves_data : update Reserve Data = Data /\ update Zero Data = Unwritten.
Proof. split; reflexivity. Qed.

Lemma edit_local st h p n i : apply_edit st (h,p,n) i =
  if (p <=? i) && (i <? p+n) then update h (st i) else st i.
Proof. reflexivity. Qed.
Lemma edit_preserves_outside st h p n i : i < p \/ p+n <= i ->
  apply_edit st (h,p,n) i = st i.
Proof.
  rewrite edit_local. intros R. destruct (Nat.leb_spec p i), (Nat.ltb_spec i (p+n)); cbn; auto; lia.
Qed.

Lemma reserve_changes_exactly_holes st p n i :
  apply_edit st (Reserve,p,n) i <> st i <-> p <= i < p+n /\ st i = Hole.
Proof.
  unfold apply_edit. destruct (Nat.leb_spec p i), (Nat.ltb_spec i (p+n));
    destruct (st i); cbn; intuition (try discriminate; lia).
Qed.
Lemma reserve_idempotent st p n i :
  apply_edit (apply_edit st (Reserve,p,n)) (Reserve,p,n) i = apply_edit st (Reserve,p,n) i.
Proof.
  unfold apply_edit. destruct ((p <=? i) && (i <? p+n)), (st i); reflexivity.
Qed.
(* Sectors are 512 bytes. In case 17 the test's measured file block is
   initialized by pwrite, then only bytes 128..255 are zeroed. Its FIEMAP
   class is data, not a claim that every byte in a data extent is nonzero. *)
Definition sector_phase block (cells : list (list kind)) :=
  map (flat_map (fun k => repeat k 128)) cells ++ [repeat Data block].
Definition sector_plan block := map (sector_phase block) row.
Lemma phase_maps block keep : length (sector_phase block (phase keep)) = 17.
Proof. unfold sector_phase; rewrite length_app, length_map, phase_count; reflexivity. Qed.

(* The first 16 cases edit whole 64-KiB regions. Compare their compact
   state with running the same edits at the sector offsets FIEMAP reports. *)
Definition sector_edit (e : edit) : edit :=
  let '(how,p,n) := e in (how,128*p,128*n).

Lemma run_at_sector ops cell_state sector_state c d : d < 128 ->
  sector_state (128*c+d) = cell_state c ->
  fold_left apply_edit (map sector_edit ops) sector_state (128*c+d) =
  fold_left apply_edit ops cell_state c.
Proof.
  intros D. revert cell_state sector_state. induction ops as [|[[how p] n] ops IH];
    intros cells sectors Same; [exact Same|].
  cbn [map fold_left sector_edit]. apply IH. rewrite !edit_local, Same.
  destruct (Nat.leb_spec p c), (Nat.ltb_spec c (p+n)),
           (Nat.leb_spec (128*p) (128*c+d)), (Nat.ltb_spec (128*c+d) (128*p+128*n));
    simpl andb; try reflexivity; lia.
Qed.

Lemma region_sector cells c d : d < 128 ->
  nth_error (flat_map (fun k : kind => repeat k 128) cells) (128*c+d) = nth_error cells c.
Proof.
  intros D. revert c. induction cells as [|k cells IH]; intros [|c].
  - destruct d; reflexivity.
  - rewrite nth_error_nil; reflexivity.
  - change (nth_error (repeat k 128 ++ flat_map (fun v => repeat v 128) cells) d = Some k).
    rewrite nth_error_app1 by (rewrite repeat_length; lia). now apply nth_error_repeat.
  - cbn [flat_map]. rewrite nth_error_app2 by (rewrite repeat_length; lia).
    rewrite repeat_length. replace (128*S c+d-128) with (128*c+d) by lia. apply IH.
Qed.

Theorem accepted_aligned_sector ops before sectors ss c d : c < 5 -> d < 128 ->
  sectors (128*c+d) = before c ->
  let cells := map (fold_left apply_edit ops before) [0;1;2;3;4] in
  accepts (flat_map (fun k => repeat k 128) cells) ss = true ->
  nth_error (expand ss) (128*c+d) =
    Some (fold_left apply_edit (map sector_edit ops) sectors (128*c+d)).
Proof.
  intros C D Same cells A. apply accepts_exact in A. apply cover_expand in A.
  rewrite A, region_sector by assumption. unfold cells. rewrite nth_error_map.
  change [0;1;2;3;4] with (seq 0 5).
  rewrite nth_error_seq, (proj2 (Nat.ltb_lt c 5) C). simpl option_map.
  now rewrite (run_at_sector ops before sectors c d D Same).
Qed.
