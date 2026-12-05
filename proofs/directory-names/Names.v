(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat NArith Lia Sorting.Sorted.
Require Row Frame Leaf.
Import ListNotations.
Local Open Scope bool_scope.
Definition width_len := 2. Definition reserved := 6. Definition room := 256.
Definition maximum := room-1. Definition width_ino := 8.
Definition start := width_len+reserved. Definition end_name := start+room.
Definition stride := end_name+width_ino.
Definition zeroes := repeat 0%N.
Inductive name_rule := Nonempty | Fits | NotDot | NotDotDot | NoNul | NoSlash.
Definition rules := [Nonempty;Fits;NotDot;NotDotDot;NoNul;NoSlash].
Definition pass (n:list N) r := match r with Nonempty=>negb (length n=?0) | Fits=>length n<=?maximum |
 NotDot=>negb (Frame.equal n [46]%N) | NotDotDot=>negb (Frame.equal n [46;46]%N) |
 NoNul=>negb (existsb (N.eqb 0) n) | NoSlash=>negb (existsb (N.eqb 47) n) end.
Definition valid n := forallb (pass n) rules.
Definition component (n:list N) := 0<length n<=maximum /\ n<>[46]%N /\ n<>[46;46]%N /\ ~In 0%N n /\ ~In 47%N n.
Lemma contained x n : existsb (N.eqb x) n=true <-> In x n.
Proof. rewrite existsb_exists;split;[intros (y&I&E);now apply N.eqb_eq in E as ->|eauto using N.eqb_refl]. Qed.
Lemma valid_exact n : valid n=true <-> component n.
Proof. unfold valid,rules,component;cbn [forallb pass]. rewrite !Bool.andb_true_iff,!Bool.negb_true_iff,Nat.leb_le,Nat.eqb_neq.
 repeat rewrite <- Bool.not_true_iff_false; rewrite !Frame.equal_true,!contained;intuition lia. Qed.
Record entry := E {name:list N; inode:N}.
Definition payload e := name e ++ zeroes (room-length (name e)).
Definition encode e := Row.put width_len (N.of_nat (length (name e))) ++ zeroes reserved ++ payload e ++ Row.put width_ino (inode e).
Definition lex : list N->list N->bool := fix go a b := match a,b with [],[]=>false|[],_=>true|_,[]=>false|
 x::xs,y::ys=>match (x?=y)%N with Lt=>true|Eq=>go xs ys|Gt=>false end end.
Definition after prev n := match prev with None=>true|Some p=>lex p n end.
Definition admissible prev parent e := component (name e) /\ after prev (name e)=true /\ (0<inode e<=parent)%N.
Definition an_inode parent v := ((0<?v) && (v<=?parent))%N.
Definition offsets (b:list N) := let tail:=skipn width_len b in let body:=skipn reserved tail in
 (firstn width_len b,firstn reserved tail, firstn room body,skipn room body).
Definition decode prev parent b := let '(len,gap,buf,ino):=offsets b in
 let n:=N.to_nat (Row.get len) in let nm:=firstn n buf in let v:=Row.get ino in
 if (length b=?stride) && (n<=?maximum) && Frame.equal gap (zeroes reserved) && Frame.equal (skipn n buf) (zeroes (room-n)) &&
 valid nm && after prev nm && an_inode parent v then Some (E nm v) else None.
Lemma take_head {A} (xs ys:list A) : firstn (length xs) (xs++ys)=xs.
Proof. rewrite firstn_app,firstn_all,Nat.sub_diag;cbn;apply app_nil_r. Qed.
Lemma drop_head {A} (xs ys:list A) : skipn (length xs) (xs++ys)=ys.
Proof. rewrite skipn_app,skipn_all,Nat.sub_diag;reflexivity. Qed.
Lemma payload_length e : length (name e)<=room -> length (payload e)=room.
Proof. unfold payload,zeroes;rewrite length_app,repeat_length;lia. Qed.
Lemma encode_length e : length (name e)<=room -> length (encode e)=stride.
Proof. intro H;unfold encode,zeroes;rewrite !length_app,!Row.put_length,repeat_length,payload_length by assumption;reflexivity. Qed.
Lemma offset_fields a b c d : length a=width_len -> length b=reserved -> length c=room -> offsets (a++b++c++d)=(a,b,c,d).
Proof. intros A B C;unfold offsets;rewrite <-A,<-B,<-C;repeat rewrite drop_head;repeat rewrite take_head;reflexivity. Qed.
Theorem decode_encode prev parent e : admissible prev parent e -> (inode e<Row.bound width_ino)%N -> decode prev parent (encode e)=Some e.
Proof. intros [V [O I]] Fit. assert (L:length (name e)<=room) by (destruct V as [[? ?] _];unfold maximum in *;lia).
 assert (Len:(N.of_nat (length (name e))<Row.bound width_len)%N) by (change (N.of_nat (length (name e))<65536)%N;unfold room in L;lia).
 unfold decode. rewrite encode_length by assumption. unfold encode;rewrite offset_fields by (apply Row.put_length || apply repeat_length || now apply payload_length).
 rewrite !Row.get_put by assumption. rewrite Nat2N.id. unfold payload. rewrite take_head,drop_head,!Nat.eqb_refl.
 destruct V as [B Rest];rewrite (proj2 (Nat.leb_le _ _) (proj2 B)),!(proj2 (Frame.equal_true _ _) eq_refl),(proj2 (valid_exact _) (conj B Rest)),O.
 unfold an_inode;rewrite (proj2 (N.ltb_lt _ _) (proj1 I)),(proj2 (N.leb_le _ _) (proj2 I));now destruct e. Qed.

Lemma octet_parts n bs : Row.octets bs -> Row.octets (firstn n bs) /\ Row.octets (skipn n bs).
Proof. intro H;rewrite <-(firstn_skipn n bs) in H;apply Forall_app in H;exact H. Qed.
(* Even a checksum-valid row cannot hide a second byte spelling of a name,
   an unused reference in padding, or a zero/future inode birth. *)
Theorem accepted_canonical prev parent b e : Row.octets b -> decode prev parent b=Some e ->
 b=encode e /\ admissible prev parent e.
Proof. intros Bytes;unfold decode,offsets.
 set (len:=firstn width_len b);set (tail:=skipn width_len b);set (gap:=firstn reserved tail);set (body:=skipn reserved tail);
 set (buf:=firstn room body);set (ino:=skipn room body);set (n:=N.to_nat (Row.get len));set (nm:=firstn n buf);set (v:=Row.get ino).
 destruct (_ && an_inode parent v) eqn:G;[intros [= <-]|discriminate]. unfold an_inode in G;repeat rewrite Bool.andb_true_iff in G.
 destruct G as [[[[[[S L] Gap] Pad] V] O] [Lo Hi]];apply Nat.eqb_eq in S;apply Nat.leb_le in L;apply Frame.equal_true in Gap,Pad;apply valid_exact in V;apply N.ltb_lt in Lo;apply N.leb_le in Hi.
 split;[|unfold admissible;cbn;intuition].
 assert (L1:length len=width_len) by (unfold len;rewrite length_firstn,S;reflexivity).
 assert (L2:length buf=room) by (unfold buf,body,tail;rewrite length_firstn,!length_skipn,S;reflexivity).
 assert (L3:length ino=width_ino) by (unfold ino,body,tail;rewrite !length_skipn,S;reflexivity).
 assert (LN:length nm=n) by (unfold nm;rewrite length_firstn,L2;unfold maximum in L;lia).
 assert (P:Row.put width_len (N.of_nat (length nm))=len).
 { rewrite LN;unfold n;rewrite N2Nat.id,<-L1;apply Row.put_get;unfold len;apply (proj1 (octet_parts _ _ Bytes)). }
 assert (Q:Row.put width_ino v=ino) by (rewrite <-L3;apply Row.put_get;unfold ino,body,tail;exact (proj2 (octet_parts _ _ (proj2 (octet_parts _ _ (proj2 (octet_parts _ _ Bytes))))))).
 assert (Split:b=len++gap++buf++ino).
 { unfold len,gap,buf,ino;rewrite firstn_skipn;unfold body;rewrite firstn_skipn;unfold tail;now rewrite firstn_skipn. }
 assert (Chars:buf=nm++zeroes (room-n)) by (unfold nm;rewrite <-Pad;now rewrite firstn_skipn).
 unfold encode,payload;cbn [name inode];rewrite P,Q,LN,<-Gap,<-Chars;exact Split. Qed.

Lemma lex_irrefl n : lex n n=false.
Proof. induction n;[reflexivity|cbn;now rewrite N.compare_refl]. Qed.
Lemma lex_trans a b c : lex a b=true -> lex b c=true -> lex a c=true.
Proof. revert b c;induction a as [|x xs IH]; intros [|y ys] [|z zs];cbn;try discriminate;auto.
 destruct (x?=y)%N eqn:X,(y?=z)%N eqn:Y;try discriminate.
 - apply N.compare_eq_iff in X,Y;subst;rewrite N.compare_refl;apply IH.
 - apply N.compare_eq_iff in X;subst;rewrite Y;auto.
 - apply N.compare_eq_iff in Y;subst;rewrite X;auto.
 - assert (Z:(x?=z)%N=Lt) by (exact (proj2 (N.compare_lt_iff _ _) (N.lt_trans _ _ _ (proj1 (N.compare_lt_iff _ _) X) (proj1 (N.compare_lt_iff _ _) Y))));rewrite Z;auto. Qed.
Fixpoint read_rows prev parent bs := match bs with []=>Some [] | row::rs=>
 match decode prev parent row with None=>None | Some e=>match read_rows (Some (name e)) parent rs with None=>None|Some es=>Some (e::es) end end end.
Definition precedes (a b:list N) := lex a b=true.
Theorem ordered_directory prev parent rows es : Forall Row.octets rows -> read_rows prev parent rows=Some es ->
 StronglySorted precedes (map name es) /\ Forall (fun n=>after prev n=true) (map name es) /\ rows=map encode es.
Proof. intro Bytes;revert prev es;induction Bytes as [|r rs Oct T IH];intros prev es;cbn [read_rows].
 - intros [= <-];simpl;repeat split;constructor.
 - destruct (decode prev parent r) as [e|] eqn:E;try discriminate;destruct (read_rows (Some (name e)) parent rs) as [more|] eqn:R;try discriminate.
   intros [= <-];destruct (accepted_canonical _ _ _ _ Oct E) as [-> [_ [P _]]];destruct (IH _ _ R) as [S [F ->]];cbn [map].
   split;[constructor;assumption|split;[constructor;[exact P|]|reflexivity]]. eapply Forall_impl;[|exact F];intros n H;destruct prev;cbn in *;eauto using lex_trans. Qed.
Corollary no_duplicate_names prev parent bs es : Forall Row.octets bs -> read_rows prev parent bs=Some es -> NoDup (map name es).
Proof. intros B R;destruct (ordered_directory _ _ _ _ B R) as [S _];induction S as [|a rest Sorted IH All];constructor;auto.
 intro I;rewrite Forall_forall in All;specialize (All _ I);unfold precedes in All;rewrite lex_irrefl in All;discriminate. Qed.

Inductive writable parent : option (list N) -> list entry -> Prop :=
| Empty prev : writable parent prev []
| Next prev e es : admissible prev parent e -> (inode e<Row.bound width_ino)%N ->
 writable parent (Some (name e)) es -> writable parent prev (e::es).
Lemma write_read prev parent es : writable parent prev es -> read_rows prev parent (map encode es)=Some es.
Proof. induction 1;cbn [map read_rows];[reflexivity|now rewrite decode_encode,IHwritable by assumption]. Qed.
Definition tree_tag := 6.
Definition recover parent b := match Leaf.decode Frame.maximum tree_tag stride b with Some rs=>read_rows None parent rs|None=>None end.
Theorem leaf_inverse parent es : writable parent None es -> length es<=Leaf.limit Frame.maximum stride ->
 recover parent (Leaf.encode tree_tag stride (map encode es))=Some es.
Proof. intros W L. assert (U:Leaf.uniform stride (map encode es)).
 { clear L;induction W;cbn [map];constructor;auto. apply encode_length. destruct H as [[[Lo Hi] _] _];unfold maximum in Hi;lia. }
 unfold recover;rewrite Leaf.leaf_roundtrip;[apply write_read;assumption|unfold Leaf.profile;repeat split;first [apply Nat.ltb_lt;reflexivity|apply Nat.leb_le;reflexivity]|exact U|now rewrite length_map]. Qed.
