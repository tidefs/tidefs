(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat NArith Lia.
Require Row Leaf Catalog.
Import ListNotations.
Open Scope bool_scope.

Inductive field := Magic | Format | Kind | Len | Object | Version | Ordinal | Dataset.
Definition fields := [Magic;Format;Kind;Len;Object;Version;Ordinal;Dataset].
Definition width f := match f with Magic|Version|Ordinal=>8 | Format|Kind=>2 | Len=>4 | Object|Dataset=>16 end.
Definition same (a b:field) := match a,b with Magic,Magic|Format,Format|Kind,Kind|Len,Len|Object,Object|
 Version,Version|Ordinal,Ordinal|Dataset,Dataset=>true | _,_=>false end.
Fixpoint pos xs f := match xs with []=>0 | x::tl=>if same x f then 0 else width x+pos tl f end.
Definition head_size := fold_right (fun f n => width f+n) 0 fields.
Definition total := 4096.
Definition maximum := total-head_size.
Definition magic := [84;73;68;69;70;82;77;0]%N.
Inductive kind := Data | Metadata.
Definition code k := match k with Data=>1%N | Metadata=>2%N end.
Record key := K { ty:kind; object:list N; version:N; ordinal:N; owner:list N }.
Definition typed k := length (owner k)=16 /\ length (object k)=16 /\ (version k<Row.bound 8)%N /\ (ordinal k<Row.bound 8)%N.
Definition part k n f := match f with Magic=>magic | Format=>Row.put 2 1 | Kind=>Row.put 2 (code (ty k))
 | Len=>Row.put 4 (N.of_nat n) | Object=>object k | Version=>Row.put 8 (version k) | Ordinal=>Row.put 8 (ordinal k) | Dataset=>owner k end.
Definition header k n := flat_map (part k n) fields.
Definition region (b:list N) f := firstn (width f) (skipn (pos fields f) b).
Lemma shape k n f : typed k -> length (part k n f)=width f.
Proof. intros (A&B&C&D); destruct f; first [apply Row.put_length|exact A|exact B|reflexivity]. Qed.
Lemma header_length k n : typed k -> length (header k n)=head_size.
Proof. intros T. unfold header,head_size; induction fields as [|f fs IH];simpl; auto. rewrite length_app,IH,shape by assumption; reflexivity. Qed.
Lemma read_part k n fs f : typed k -> In f fs ->
 firstn (width f) (skipn (pos fs f) (flat_map (part k n) fs))=part k n f.
Proof. intro T; induction fs as [|x tl IH]; simpl; [tauto|]. intros I.
 assert (Eq:forall a b, same a b=true <-> a=b) by (destruct a,b; simpl;intuition congruence).
 destruct (same x f) eqn:E.
 - apply Eq in E; subst. cbn [skipn]; rewrite <-(shape k n f T) at 1. apply Catalog.cut.
 - destruct I as [->|I]; [rewrite (proj2 (Eq f f) eq_refl) in E;discriminate|]. rewrite skipn_app,shape by assumption.
   rewrite skipn_all2 by (rewrite shape by assumption;lia). cbn [app]. replace (width x+pos tl f-width x) with (pos tl f) by lia. now apply IH.
Qed.
Lemma header_part k n f : typed k -> region (header k n) f=part k n f.
Proof. intro T; apply read_part; auto. destruct f; simpl;tauto. Qed.

Definition hash_fn := list N -> list N. (* No collision-freedom axiom. *)
Record reference := Ref { identity:key; declared:nat; digest:list N }.
Definition image k payload := header k (length payload) ++ payload ++ repeat 0%N (maximum-length payload).
Definition body (b:list N) := skipn head_size b.
Definition take r b := firstn (declared r) (body b).
Definition pad r b := skipn (declared r) (body b).
Definition equal (xs ys:list N) := if list_eq_dec N.eq_dec xs ys then true else false.
Lemma equal_true a b : equal a b=true <-> a=b.
Proof. unfold equal; destruct (list_eq_dec _ _ _); intuition congruence. Qed.
Inductive guard := Size | Bound | Header | Padding | Digest.
Definition checks := [Size;Bound;Header;Padding;Digest].
Definition passes (hash:hash_fn) r b g := match g with Size=>length b=?total | Bound=>declared r<=?maximum
 | Header=>equal (firstn head_size b) (header (identity r) (declared r))
 | Padding=>forallb (N.eqb 0) (pad r b) | Digest=>equal (hash b) (digest r) end.
Definition verify hash r b := if forallb (passes hash r b) checks then Some (take r b) else None.
Lemma zero_pad xs : forallb (N.eqb 0) xs=true <-> xs=repeat 0%N (length xs).
Proof. induction xs as [|x xs IH]; [split;auto|]. cbn [forallb length repeat].
 rewrite Bool.andb_true_iff,N.eqb_eq,IH. split; [intros [<- H]; now rewrite <-H|intros [= E H]; auto]. Qed.
Lemma verify_checks hash r b p : verify hash r b=Some p <->
 length b=total /\ declared r<=maximum /\ firstn head_size b=header (identity r) (declared r) /\
 pad r b=repeat 0%N (length (pad r b)) /\ hash b=digest r /\ p=take r b.
Proof. unfold verify. assert (G: forallb (passes hash r b) checks=true <->
 length b=total /\ declared r<=maximum /\ firstn head_size b=header (identity r) (declared r) /\
 pad r b=repeat 0%N (length (pad r b)) /\ hash b=digest r).
 { cbn [checks forallb passes]; repeat rewrite Bool.andb_true_iff; rewrite Nat.eqb_eq,Nat.leb_le,zero_pad,!equal_true;tauto. }
 destruct (forallb _ _) eqn:T.
 - split; [intros [= <-];tauto|intros (?&?&?&?&?&->);reflexivity].
 - split; [discriminate|intros (?&?&?&?&?&?); exfalso; assert (false=true) by tauto;discriminate]. Qed.
Lemma image_parts k p : typed k -> length p<=maximum ->
 length (image k p)=total /\ firstn head_size (image k p)=header k (length p) /\
 body (image k p)=p++repeat 0%N (maximum-length p).
Proof. intros T L. unfold image,body.
 split; [rewrite !length_app,repeat_length,header_length by assumption; change (length p<=4032) in L; change (64+(length p+(4032-length p))=4096);lia|].
 rewrite <-(header_length k (length p) T). apply Catalog.cut. Qed.
Theorem verify_exact hash r b p : typed (identity r) ->
 (verify hash r b=Some p <-> length p=declared r /\ length p<=maximum /\ b=image (identity r) p /\ hash b=digest r).
Proof. intro T; rewrite verify_checks. split.
 - intros (L&B&H&Z&D&->). assert (LB:length (body b)=maximum) by (unfold body,maximum;rewrite length_skipn,L;reflexivity).
   assert (LT:length (take r b)=declared r) by (unfold take;rewrite length_firstn,LB;lia).
   assert (LZ:length (pad r b)=maximum-declared r) by (unfold pad;rewrite length_skipn,LB;reflexivity).
   split;auto;split;[lia|];split;auto. unfold image. rewrite LT,<-H,<-LZ,<-Z. unfold take,pad. rewrite firstn_skipn. unfold body. now rewrite firstn_skipn.
 - intros (L&B&->&D). destruct (image_parts (identity r) p T B) as (Size&Head&Body).
   split;auto;split;[lia|];split;[now rewrite <-L|]. unfold pad,take; rewrite Body,<-L. destruct (Catalog.cut p (repeat 0%N (maximum-length p))) as [First Skip].
   rewrite Skip,First,repeat_length;auto.
Qed.

Definition writer hash k p := if length p<=?maximum then
 Some (Ref k (length p) (hash (image k p)), image k p) else None.
Theorem writer_reader hash k p r b : typed k -> writer hash k p=Some (r,b) -> verify hash r b=Some p.
Proof. intro T; unfold writer. destruct (length p<=?maximum) eqn:B; try discriminate.
 intros [= <- <-]; apply Nat.leb_le in B. apply verify_exact; simpl; tauto. Qed.
Theorem accepted_field hash r b payload f : typed (identity r) -> verify hash r b=Some payload ->
 region (firstn head_size b) f=part (identity r) (declared r) f.
Proof. intros T V. apply verify_checks in V as (_&_&H&_). rewrite H; now apply header_part. Qed.

(* Scope the read to one member. The raw read either fails or supplies the
   exact bytes observed at the requested offset. No assumption about ownership
   is made on this byte array; it is derived from the accepted wire header. *)
Definition disk := N -> option (list N).
Definition map_name := [84;73;68;69;58;86;79;76;58;77;65;80;58;118;49;0]%N.
Definition map_key q := let r:=Catalog.edge q in K Metadata map_name (Row.revision r) 0 (Catalog.owner q).
Definition representable k := (length (owner k)=?16) && (length (object k)=?16) &&
 (version k <? Row.bound 8)%N && (ordinal k <? Row.bound 8)%N.
Lemma representable_typed k : representable k=true <-> typed k.
Proof. unfold representable,typed; repeat rewrite Bool.andb_true_iff; repeat rewrite Nat.eqb_eq;repeat rewrite N.ltb_lt;tauto. Qed.
Definition requested q := Ref (map_key q) (N.to_nat (Row.payload_len (Catalog.edge q))) (Row.digest (Catalog.edge q)).
Definition fetch hash (read:disk) q := match Catalog.obj q with Catalog.Other=>None | Catalog.VolumeMap=>
 if representable (map_key q) then match read (Row.offset (Catalog.edge q)) with
 | Some bytes => verify hash (requested q) bytes | None => None end else None end.
Definition owner_at (read:disk) off := option_map (fun bytes=>region (firstn head_size bytes) Dataset) (read off).
Theorem fetch_owner_checked hash read : Catalog.owner_checked (fetch hash read) (owner_at read).
Proof. intros q p H. unfold fetch in H; destruct (Catalog.obj q); try discriminate.
 destruct (representable (map_key q)) eqn:T; try discriminate. apply representable_typed in T.
 unfold owner_at. destruct (read _) as [b|] eqn:R; try discriminate. cbn [option_map].
 now rewrite (accepted_field hash (requested q) b p Dataset T H). Qed.
Theorem catalog_read_owner hash read max pool cat es e parent rs :
 Catalog.recover_catalog max pool cat=Some es -> In e es ->
 Catalog.recover_selected (fetch hash read) parent (Catalog.dataset e) es=Some rs ->
 exists r, Catalog.volume_link parent e=Some r /\ owner_at read (Row.offset r)=Some (Catalog.dataset e).
Proof. eapply Catalog.no_cross_owner; apply fetch_owner_checked. Qed.

(* Before the syscall: bind both parts of the member identity and reject
   non-virgin placements or incomplete/misaligned slots in either label. *)
Definition label := 1048576%N.
Definition block := 4096%N.
Example block_width : N.of_nat total=block. Proof. vm_compute;reflexivity. Qed.
Record member := M { pool_id:list N; member_id:list N }.
Definition same_member a b := equal (pool_id a) (pool_id b) && equal (member_id a) (member_id b).
Lemma same_member_exact a b : same_member a b=true <-> a=b.
Proof. unfold same_member; rewrite Bool.andb_true_iff,!equal_true; destruct a,b; simpl; intuition congruence. Qed.
Definition slot size off := (off mod block =? 0)%N && (label <=? off)%N && (off <? size-label)%N.
Definition layout size := (2*label+block <= size)%N /\ (size mod block=0)%N.
Lemma slot_exact size off : layout size -> (slot size off=true <->
 (off mod block=0)%N /\ (label<=off)%N /\ (off+block <= size-label)%N).
Proof. intros (S&A). unfold slot; rewrite !Bool.andb_true_iff,N.eqb_eq,N.leb_le,N.ltb_lt.
 pose proof (N.div_mod off block ltac:(discriminate)) as O.
 pose proof (N.div_mod size block ltac:(discriminate)) as Z.
 unfold label,block in *. split.
 - intros [[M Lo] Hi]. split;auto. split;auto. lia.
 - intros [M [Lo Hi]]. split; [auto|lia].
Qed.
Inductive admission := MemberMatches | Virgin | InSlot.
Definition admission_checks := [MemberMatches;Virgin;InSlot].
Definition admits reader size target allocation off g := match g with
 | MemberMatches=>same_member reader target | Virgin=>(allocation=?1)%N | InSlot=>slot size off end.
Definition read_frame hash (raw:disk) reader size target allocation off ref :=
 if forallb (admits reader size target allocation off) admission_checks then
   match raw off with Some b=>verify hash ref b | None=>None end else None.
Theorem member_read_exact hash raw reader size target allocation off ref p : layout size -> typed (identity ref) ->
 (read_frame hash raw reader size target allocation off ref=Some p <-> reader=target /\ allocation=1%N /\
 (off mod block=0)%N /\ (label<=off)%N /\ (off+block<=size-label)%N /\ exists b, raw off=Some b /\
 length p=declared ref /\ length p<=maximum /\ b=image (identity ref) p /\ hash b=digest ref).
Proof. intros L T. assert (G:forallb (admits reader size target allocation off) admission_checks=true <->
 reader=target /\ allocation=1%N /\ (off mod block=0)%N /\ (label<=off)%N /\ (off+block<=size-label)%N).
 { cbn [forallb admission_checks admits]; rewrite !Bool.andb_true_iff, same_member_exact,N.eqb_eq,slot_exact by assumption. tauto. }
 unfold read_frame; destruct (forallb _ _) eqn:A.
 - destruct (raw off) as [b|] eqn:R.
   + rewrite verify_exact by exact T. split; [intros H;assert (exists v,Some b=Some v /\ length p=declared ref /\ length p<=maximum /\ v=image (identity ref) p /\ hash v=digest ref) by (exists b;auto);tauto|].
     intros (_&_&_&_&_&v&[= <-]&E); exact E.
   + split; [discriminate|intros (_&_&_&_&_&v&E&_);discriminate].
 - split; [discriminate|intros;exfalso;assert (false=true) by tauto;discriminate]. Qed.

Definition member_fetch hash raw m size q := match Catalog.obj q with Catalog.Other=>None | Catalog.VolumeMap=>
 if representable (map_key q) then read_frame hash raw m size m (Row.allocation (Catalog.edge q))
 (Row.offset (Catalog.edge q)) (requested q) else None end.
Theorem member_fetch_owner hash raw m size : Catalog.owner_checked (member_fetch hash raw m size) (owner_at raw).
Proof. intros q p H. unfold member_fetch in H; destruct (Catalog.obj q); try discriminate.
 destruct (representable (map_key q)) eqn:T; try discriminate. apply representable_typed in T.
 unfold read_frame in H. destruct (forallb _ _) eqn:A; try discriminate. unfold owner_at.
 destruct (raw _) as [b|] eqn:R; try discriminate. cbn [option_map].
 now rewrite (accepted_field hash (requested q) b p Dataset T H). Qed.
Theorem catalog_member_owner hash raw m size max pool cat es e parent rs :
 Catalog.recover_catalog max pool cat=Some es -> In e es ->
 Catalog.recover_selected (member_fetch hash raw m size) parent (Catalog.dataset e) es=Some rs ->
 exists r, Catalog.volume_link parent e=Some r /\ owner_at raw (Row.offset r)=Some (Catalog.dataset e).
Proof. eapply Catalog.no_cross_owner; apply member_fetch_owner. Qed.
