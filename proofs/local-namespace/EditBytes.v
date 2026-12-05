(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Arith.PeanoNat Bool.Bool Lia.
Require Import EditLayout.
Import ListNotations.

(* Absolute half-open interval. A disjoint range can have hi < lo: its
   endpoints must not be subtracted and used as a Rust slice in that case. *)
Definition overlap_with {T} (add high low:T->T->T) base size start span :=
  (high start base, low (add start span) (add base size)).
Definition overlap := overlap_with Nat.add Nat.max Nat.min.
Definition covers_with {T B} (both:B->B->B) (eq:T->T->B) (add:T->T->T) base size lo hi :=
  both (eq lo base) (eq hi (add base size)).
Definition full := covers_with andb Nat.eqb Nat.add.
Inductive operation := Write | Punch.
Inductive action := Borrow | Copy | Clear | Resize.
Definition decide_with {B R} (choose:B->R->R->R) (borrow copy clear resize:R) op (whole touched:B) :=
  match op with Write => choose whole borrow (choose touched copy resize)
  | Punch => choose touched clear resize end.
Definition decide := decide_with (fun (b:bool) x y => if b then x else y) Borrow Copy Clear Resize.
Definition offsets_with {T} (sub:T->T->T) base start lo hi := (sub lo base, sub lo start, sub hi lo).
Definition offsets := offsets_with Nat.sub.
Lemma edit_slice_bounds base size start span : let '(lo,hi) := overlap base size start span in
  let '(dst,src,n) := offsets base start lo hi in lo<hi ->
  base+dst=lo /\ start+src=lo /\ dst+n<=size /\ src+n<=span /\ lo+n=hi.
Proof. unfold overlap,overlap_with,offsets,offsets_with; lia. Qed.
Lemma full_slice_bounds base size start span : let '(lo,hi) := overlap base size start span in
  full base size lo hi=true -> start<=base /\ base-start+size<=span.
Proof. unfold overlap,overlap_with,full,covers_with; rewrite andb_true_iff,!Nat.eqb_eq; lia. Qed.

Section Bytes.
Context {Byte:Type} (zero:Byte).
Definition grow size (old:list Byte) := firstn size (old ++ repeat zero size).
Lemma grow_length size old : length (grow size old)=size.
Proof. unfold grow; rewrite length_firstn,length_app,repeat_length; lia. Qed.
Lemma grow_nth size old j : j<size -> nth j (grow size old) zero = nth j old zero.
Proof. intro J. unfold grow; rewrite nth_firstn. destruct (Nat.ltb_spec j size); [|lia].
  destruct (Nat.lt_ge_cases j (length old)); [apply app_nth1; lia|rewrite app_nth2,nth_repeat by lia; symmetry; apply nth_overflow; lia]. Qed.
Definition part off n (bs:list Byte) := firstn n (skipn off bs).
Lemma part_length off n bs : off+n<=length bs -> length (part off n bs)=n.
Proof. unfold part; rewrite length_firstn,length_skipn; lia. Qed.
Lemma part_nth off n bs j : j<n -> nth j (part off n bs) zero = nth (off+j) bs zero.
Proof. unfold part; rewrite nth_firstn,nth_skipn; destruct (Nat.ltb_spec j n); auto; lia. Qed.
Definition patch dst (ins buf:list Byte) := firstn dst buf ++ ins ++ skipn (dst+length ins) buf.
Lemma patch_length dst ins buf : dst+length ins<=length buf -> length (patch dst ins buf)=length buf.
Proof. unfold patch; rewrite !length_app,length_firstn,length_skipn; lia. Qed.
Lemma patch_nth dst ins buf j : dst+length ins<=length buf -> j<length buf ->
  nth j (patch dst ins buf) zero = if (dst<=?j) && (j<?dst+length ins) then nth (j-dst) ins zero else nth j buf zero.
Proof.
  intros Bound J. unfold patch. destruct (Nat.leb_spec dst j), (Nat.ltb_spec j (dst+length ins)); cbn [andb].
  - rewrite app_nth2, length_firstn, Nat.min_l by (rewrite ?length_firstn; lia). apply app_nth1; lia.
  - rewrite app_nth2, length_firstn, Nat.min_l by (rewrite ?length_firstn; lia).
    rewrite app_nth2,nth_skipn by lia; f_equal; lia.
  - rewrite app_nth1 by (rewrite length_firstn; lia). rewrite nth_firstn; destruct (Nat.ltb_spec j dst); auto; lia.
  - lia.
Qed.
(* For writes span is the input length. Punches have a length but no input.
   The specification uses the absolute file offset, never the chunk origin. *)
Definition input_byte op (bs:list Byte) j := match op with Write=>nth j bs zero | Punch=>zero end.
Definition expected op bs old base start span j := if (start<=?base+j) && (base+j<?start+span)
  then input_byte op bs (base+j-start) else nth j old zero.
Definition apply_edit op bs old base size start span :=
  let '(lo,hi) := overlap base size start span in let '(dst,src,n) := offsets base start lo hi in
  let buf := grow size old in match decide op (full base size lo hi) (lo<?hi) with
  | Borrow=>part src size bs | Copy=>patch dst (part src n bs) buf
  | Clear=>patch dst (repeat zero n) buf | Resize=>buf end.
Theorem bytes_exact op bs old base size start span : (op=Write -> length bs=span) ->
  let result := apply_edit op bs old base size start span in
  length result=size /\ forall j, j<size -> nth j result zero = expected op bs old base start span j.
Proof.
  intros Input; unfold apply_edit, overlap,overlap_with, offsets,offsets_with.
  set (lo:=Nat.max start base); set (hi:=Nat.min (start+span) (base+size)).
  assert (Range: forall j, j<size -> ((lo-base<=?j) && (j<?lo-base+(hi-lo)))%bool =
    ((start<=?base+j) && (base+j<?start+span))%bool).
  { intros j J; unfold lo,hi. repeat match goal with |- context[Nat.leb ?a ?b] => destruct (Nat.leb_spec a b)
    | |- context[Nat.ltb ?a ?b] => destruct (Nat.ltb_spec a b) end; cbn; try reflexivity; lia. }
  assert (Src: forall j, lo-base<=j -> lo-start+(j-(lo-base))=base+j-start) by (unfold lo; lia).
  assert (B:lo<hi -> lo-base+(hi-lo)<=size /\ lo-start+(hi-lo)<=span) by (unfold lo,hi; lia).
  assert (Keep: hi<=lo -> forall j, j<size -> ((start<=?base+j) && (base+j<?start+span))%bool=false).
  { intros H j J; rewrite <- Range by lia. destruct (Nat.leb_spec (lo-base) j), (Nat.ltb_spec j (lo-base+(hi-lo))); cbn; auto; lia. }
  destruct op.
  - specialize (Input eq_refl). destruct (full base size lo hi) eqn:F; cbn [decide decide_with].
    + unfold full,covers_with in F; apply andb_true_iff in F as [L H]; apply Nat.eqb_eq in L,H.
      assert (Bounds: start<=base /\ base+size<=start+span) by (unfold lo,hi in *; lia).
      rewrite L. split; [apply part_length; lia|]. intros j J; rewrite part_nth by lia.
      unfold expected,input_byte. destruct (Nat.leb_spec start (base+j)), (Nat.ltb_spec (base+j) (start+span)); cbn; try lia; f_equal; lia.
    + destruct (Nat.ltb_spec lo hi) as [Hit|Miss]; cbn [decide decide_with].
      * specialize (B Hit) as [D S]. assert (IL:length (part (lo-start) (hi-lo) bs)=hi-lo) by (apply part_length; lia).
        split; [rewrite patch_length, grow_length; auto; rewrite IL,grow_length; lia|].
        intros j J; rewrite patch_nth by (rewrite ?IL,grow_length; lia). rewrite IL,grow_nth by lia.
        unfold expected,input_byte; rewrite <- Range by lia. destruct (Nat.leb_spec (lo-base) j), (Nat.ltb_spec j (lo-base+(hi-lo))); cbn; auto.
        rewrite part_nth, Src by lia; reflexivity.
      * split; [apply grow_length|]. intros j J; unfold expected; rewrite Keep by lia; apply grow_nth,J.
  - destruct (Nat.ltb_spec lo hi) as [Hit|Miss]; cbn [decide decide_with].
    + specialize (B Hit) as [D S]. split; [rewrite patch_length,grow_length; auto; rewrite repeat_length,grow_length; lia|].
      intros j J; rewrite patch_nth by (rewrite ?repeat_length,grow_length; lia). rewrite repeat_length,grow_nth by lia.
      unfold expected,input_byte; rewrite <- Range by lia. destruct ((_ <=? _) && (_ <? _))%bool; [apply nth_repeat|reflexivity].
    + split; [apply grow_length|]. intros j J; unfold expected; rewrite Keep by lia; apply grow_nth,J.
Qed.
(* Relate any global file position to its actual planned slot. Across a
   boundary the payload index continues at q-start; it never restarts at 0. *)
Corollary staged_byte_at page len q op bs (prior:nat -> list Byte) start span :
  0<page -> q<len -> (op=Write -> length bs=span) ->
  let i := q / page in let j := q mod page in let size := width_at page len i in
  i<chunks_for len page /\ j<size /\
  nth j (apply_edit op bs (prior i) (i*page) size start span) zero =
    if (start<=?q) && (q<?start+span) then input_byte op bs (q-start) else nth j (prior i) zero.
Proof.
  intros P Q Input. cbv zeta. pose proof (Nat.div_mod q page ltac:(lia)) as D.
  pose proof (Nat.mod_upper_bound q page ltac:(lia)) as R.
  assert (I:q/page <= Nat.pred len / page) by (apply Nat.Div0.div_le_mono; lia).
  assert (J:q mod page < width_at page len (q/page)) by (unfold width_at,width_with; nia).
  split; [unfold chunks_for,count_with; lia|split; [exact J|]].
  rewrite (proj2 (bytes_exact op bs _ _ _ start span Input) _ J). unfold expected.
  replace (q/page*page + q mod page) with q by nia. reflexivity.
Qed.
End Bytes.
