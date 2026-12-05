(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat NArith Lia.
Require Row Resize Recovery.
Import ListNotations.

(* Format-1 leaves: the caller selects the expected tree tag and width, not
   the untrusted header. Literal runs include every reserved bit. *)
Inductive part := Literal (bs : list N) | Tag | Count | Stride.
Definition magic := [84;73;68;69;76;69;65;70]%N.
Definition layout := [Literal magic; Literal [1;0]%N; Tag; Literal [0;0;0;0]%N;
                      Count; Stride; Literal [0;0;0;0]%N].
Definition size p := match p with Literal bs => length bs | _ => 2 end.
Definition header_size := fold_right (fun p n => size p + n) 0 layout.
Fixpoint count_pos ps := match ps with [] | Count::_ => 0 | p::xs => size p + count_pos xs end.
Definition bytes t s n p := match p with Literal bs => bs
 | Tag => Row.put 2 (N.of_nat t) | Count => Row.put 2 (N.of_nat n) | Stride => Row.put 2 (N.of_nat s) end.
Definition header t s n := flat_map (bytes t s n) layout.
Definition count b := N.to_nat (Row.get (firstn 2 (skipn (count_pos layout) b))).
Definition limit max s := (max-header_size)/s.
Definition u16_bound := N.to_nat (Row.bound 2).
Definition profile t s max := 0 < s /\ t < u16_bound /\ s < u16_bound /\ header_size <= max /\ max < u16_bound.

Fixpoint split_rows n s (body:list N) := match n with 0 => [] | S k =>
  firstn s body :: split_rows k s (skipn s body) end.
Definition encode t s rows := header t s (length rows) ++ concat rows.
Inductive check := Fits | EntireHeader | ExactLength.
Definition checks := [Fits;EntireHeader;ExactLength].
Definition pass max t s (b:list N) n c := match c with
 | Fits => n <=? limit max s
 | EntireHeader => if list_eq_dec N.eq_dec (firstn header_size b) (header t s n) then true else false
 | ExactLength => length b =? header_size + n*s end.
Definition decode max t s b := let n := count b in
  if forallb (pass max t s b n) checks then Some (split_rows n s (skipn header_size b)) else None.
Definition uniform s (rows:list (list N)) := Forall (fun r => length r = s) rows.

Lemma header_length t s n : length (header t s n) = header_size.
Proof. unfold header,header_size,layout; cbn [flat_map fold_right];
  repeat rewrite length_app; cbn [bytes size]; repeat rewrite Row.put_length; reflexivity. Qed.
Lemma count_header t s n rest : n < u16_bound -> count (header t s n ++ rest) = n.
Proof. intro Fit. set (prefix := magic ++ [1;0]%N ++ Row.put 2 (N.of_nat t) ++ [0;0;0;0]%N).
  set (suffix := Row.put 2 (N.of_nat s) ++ [0;0;0;0]%N).
  assert (E: header t s n ++ rest = prefix ++ Row.put 2 (N.of_nat n) ++ suffix ++ rest).
  { unfold prefix,suffix,header,layout; cbn [flat_map bytes]; rewrite app_nil_r; repeat rewrite <-app_assoc; reflexivity. }
  assert (L: length prefix = count_pos layout) by (unfold prefix; repeat rewrite length_app; rewrite Row.put_length; reflexivity).
  unfold count; rewrite E, <- L, skipn_app,skipn_all,Nat.sub_diag; cbn [app skipn].
  rewrite <- (Row.put_length 2 (N.of_nat n)) at 1. rewrite firstn_app,firstn_all,Nat.sub_diag. cbn [firstn]; rewrite app_nil_r.
  rewrite Row.get_put; [apply Nat2N.id|]. unfold u16_bound in Fit; lia.
Qed.
Lemma checks_iff max t s b n : forallb (pass max t s b n) checks = true <->
 n <= limit max s /\ firstn header_size b = header t s n /\ length b = header_size+n*s.
Proof. cbn [checks forallb pass]; destruct (list_eq_dec _ _ _);
 repeat rewrite Bool.andb_true_iff; rewrite Nat.leb_le,Nat.eqb_eq; intuition congruence. Qed.
Lemma split_valid n s bs : length bs = n*s ->
 length (split_rows n s bs) = n /\ uniform s (split_rows n s bs) /\ concat (split_rows n s bs) = bs.
Proof. revert bs; induction n; intros bs L.
 - destruct bs; [repeat split; constructor|discriminate].
 - simpl split_rows. assert (B : length (skipn s bs) = n*s) by (rewrite length_skipn; simpl in L; lia).
   destruct (IHn _ B) as [N [W E]]. simpl length. rewrite N; split; auto. split.
   + constructor; [rewrite length_firstn; simpl in L; lia|exact W].
   + simpl concat; rewrite E; apply firstn_skipn.
Qed.
Lemma rows_split s rows : uniform s rows -> split_rows (length rows) s (concat rows) = rows /\ length (concat rows) = length rows * s.
Proof. induction 1 as [|r rs R _ [IH Len]]; simpl; auto.
 rewrite firstn_app,skipn_app, R,Nat.sub_diag,firstn_all2,skipn_all2 by lia.
 simpl. rewrite app_nil_r,IH,length_app,R,Len; auto. Qed.
Lemma profile_limit t s max : profile t s max -> limit max s < u16_bound /\
 (forall n, n <= limit max s <-> header_size+n*s <= max).
Proof. intros (S&T&W&M&B); unfold limit. split.
 - apply Nat.Div0.div_lt_upper_bound; nia.
 - intro n. split.
   + intro L. pose proof (Nat.Div0.mul_div_le (max-header_size) s); nia.
   + intro L. apply Nat.div_le_lower_bound; nia.
Qed.

Theorem leaf_roundtrip max t s rs : profile t s max -> uniform s rs -> length rs <= limit max s ->
  decode max t s (encode t s rs) = Some rs.
Proof. intros P U L. destruct (profile_limit _ _ _ P) as [Bound _].
  destruct (rows_split _ _ U) as [R B]. unfold decode,encode. rewrite count_header by lia.
  assert (Gate: forallb (pass max t s (header t s (length rs) ++ concat rs) (length rs)) checks = true).
  { apply checks_iff; split; auto. rewrite firstn_app,header_length,Nat.sub_diag; cbn [firstn]; rewrite app_nil_r.
    rewrite firstn_all2 by (rewrite header_length;lia). rewrite length_app,header_length,B; auto. }
  rewrite Gate,skipn_app,header_length,Nat.sub_diag; rewrite skipn_all2 by (rewrite header_length;lia).
  cbn [skipn app]; now rewrite R.
Qed.
Theorem leaf_exact max t s b rs : profile t s max ->
  (decode max t s b = Some rs <-> b = encode t s rs /\ uniform s rs /\ length rs <= limit max s).
Proof. intro P; split; [|intros [-> [U L]]; now apply leaf_roundtrip].
  unfold decode; destruct (forallb _ _) eqn:G; try discriminate. intros [= <-].
  apply checks_iff in G as [Cap [Hdr L]].
  assert (B : length (skipn header_size b) = count b*s) by (rewrite length_skipn;lia).
  set (rs := split_rows (count b) s (skipn header_size b)).
  change (b = encode t s rs /\ uniform s rs /\ length rs <= limit max s).
  destruct (split_valid _ _ _ B) as [Count [U Body]]. fold rs in Count,U,Body. split; [|rewrite Count;auto].
  unfold encode; rewrite Count,Body,<-Hdr; symmetry; apply firstn_skipn.
Qed.
Definition volume_tag := 4.
Definition volume_width := Row.span Row.fields.
Definition recover max c b := match decode max volume_tag volume_width b with
 | Some rs => Row.read_rows c rs | None => None end.
Theorem full_leaf_resize max c b rs w : profile volume_tag volume_width max -> (0 < Row.chunk c)%N ->
 recover max c b = Some rs -> exists wire_rows,
 b = encode volume_tag volume_width wire_rows /\ uniform volume_width wire_rows /\
 map Row.parse wire_rows = rs /\ (Resize.step (N.to_nat (Row.chunk c)) (N.to_nat (Row.capacity c)) w
   (Recovery.last_entry rs) = Resize.Refuse <-> Resize.crosses (N.to_nat (Row.chunk c)) w (Recovery.entries rs)).
Proof. intros P C H. unfold recover in H; destruct (decode _ _ _ _) as [wire|] eqn:D; try discriminate.
  exists wire; apply (leaf_exact _ _ _ _ _ P) in D as [E [U _]].
  split; auto; split; auto. split; [exact (proj2 (Row.no_skipped_rows _ _ _ H))|now apply (Recovery.decoded_resize_refusal _ wire)].
Qed.

(* The Rust writer receives flat bytes, not a row count. The remainder test
   and quotient in its adapter reconstruct precisely the rows of this model. *)
Definition encode_flat max t s (body:list N) := let n := length body / s in
  if andb (length body mod s =? 0) (n <=? limit max s) then Some (header t s n ++ body) else None.
Theorem flat_writer_reader max t s body payload : profile t s max -> encode_flat max t s body = Some payload ->
 exists rs, decode max t s payload = Some rs /\ concat rs = body /\ uniform s rs.
Proof. intros P; unfold encode_flat; destruct (andb _ _) eqn:G; try discriminate. intros [= <-].
 apply Bool.andb_true_iff in G as [M L]. apply Nat.eqb_eq in M; apply Nat.leb_le in L.
 assert (B : length body = length body / s * s) by (pose proof (Nat.div_mod (length body) s ltac:(unfold profile in P;lia)); nia).
 destruct (split_valid _ _ _ B) as [Count [U Body]]. exists (split_rows (length body/s) s body).
 split; [|auto]. pose proof (leaf_roundtrip _ _ _ _ P U ltac:(lia)) as Good.
 unfold encode in Good. now rewrite Count,Body in Good.
Qed.
Definition format1_payload := 4032.
Example format1_volume : profile volume_tag volume_width format1_payload.
Proof. unfold profile; repeat split; apply Nat.ltb_lt || apply Nat.leb_le; vm_compute; reflexivity. Qed.

Theorem full_volume_roundtrip max c rs : profile volume_tag volume_width max -> Row.accepted c rs ->
 length rs <= limit max volume_width -> recover max c (encode volume_tag volume_width (map Row.encode rs)) = Some rs.
Proof. intros P A L. assert (U : uniform volume_width (map Row.encode rs)).
 { clear L. induction A; cbn [map]; constructor; auto. apply Row.pack_length,Row.parts_shaped; assumption. }
 unfold recover; rewrite leaf_roundtrip by (rewrite ?length_map; assumption).
 now apply Row.map_roundtrip.
Qed.
