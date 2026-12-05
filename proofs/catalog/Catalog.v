(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat NArith Lia.
Require Row Leaf Recovery Resize.
Import ListNotations.

(* The catalog envelope is shared by every arm. Only tag 2 authorizes the
   ordinary volume-map interpretation; other arms retain their own decoders. *)
Inductive field := Tag | Dataset | Capacity | Reference.
Definition fields := [Tag;Dataset;Capacity;Reference].
Definition width f := match f with Dataset => 16 | Reference => Row.span Row.ref_fields | _ => 8 end.
Definition same (a b:field) := match a,b with Tag,Tag|Dataset,Dataset|Capacity,Capacity|Reference,Reference => true | _,_ => false end.
Fixpoint pos xs f := match xs with [] => 0 | x::rest => if same x f then 0 else width x + pos rest f end.
Definition slice (b:list N) f := firstn (width f) (skipn (pos fields f) b).
Definition stride := fold_right (fun f n => width f+n) 0 fields.
Record envelope := E { tag:N; dataset:list N; capacity:N; reference:list N }.
Definition parts e f := match f with Tag => Row.put (width f) (tag e) | Dataset => dataset e
 | Capacity => Row.put (width f) (capacity e) | Reference => reference e end.
Definition encode e := flat_map (parts e) fields.
Definition parse b := E (Row.get (slice b Tag)) (slice b Dataset) (Row.get (slice b Capacity)) (slice b Reference).
Definition fits e := (tag e < Row.bound 8)%N /\ length (dataset e)=16 /\
 (capacity e < Row.bound 8)%N /\ length (reference e)=width Reference.
Lemma cut {A} (x xs:list A) : firstn (length x) (x++xs)=x /\ skipn (length x) (x++xs)=xs.
Proof. rewrite firstn_app,skipn_app,firstn_all,skipn_all,Nat.sub_diag; simpl; rewrite app_nil_r; auto. Qed.
Lemma slice_aux xs e f : (forall x,length (parts e x)=width x) -> In f xs ->
 firstn (width f) (skipn (pos xs f) (flat_map (parts e) xs))=parts e f.
Proof. intros W; induction xs as [|a xs IH]; simpl; [tauto|]. intros InF.
 assert (Eq: forall u v,same u v=true <-> u=v) by (destruct u,v; simpl; intuition congruence).
 destruct (same a f) eqn:E.
 - apply Eq in E; subst. cbn [skipn]. rewrite <-(W f); apply cut.
 - destruct InF as [->|H]; [rewrite (proj2 (Eq f f) eq_refl) in E;discriminate|].
   rewrite skipn_app,W,skipn_all2 by (rewrite W;lia). cbn [app]. replace (width a + pos xs f - width a) with (pos xs f) by lia. now apply IH.
Qed.
Lemma slices_encode e f : fits e -> slice (encode e) f = parts e f.
Proof. intros (T&I&C&R). apply slice_aux; [intros []; apply Row.put_length || assumption|destruct f; simpl;tauto]. Qed.
Lemma parse_encode e : fits e -> parse (encode e)=e.
Proof. intro F. unfold parse. repeat rewrite slices_encode by exact F. destruct F as [T [I [C R]]].
 destruct e; unfold parts; simpl tag in *; simpl capacity in *; rewrite !Row.get_put by assumption; reflexivity. Qed.
Lemma encode_size e : fits e -> length (encode e)=stride.
Proof. intros [T [I [C R]]]. unfold encode,fields; cbn [flat_map]; repeat rewrite length_app;
 cbn [parts]; rewrite !Row.put_length,I,R; reflexivity. Qed.

(* The shared 64-byte placement omits the ordinal, object and dataset. They
   are supplied by the parent edge, never inferred from the child frame. *)
Definition ref_encode r := Row.pack Row.ref_fields (Row.parts r).
Definition ref_parse bs := let part := Row.slice Row.ref_fields bs in let get f := Row.get (part f) in
 Row.R 0 (get Row.Offset) (get Row.Allocation) (get Row.Revision) (get Row.PayloadLen) (get Row.Kind) (part Row.Digest).
Lemma ref_roundtrip r : Row.fits r -> Row.ordinal r=0%N -> ref_parse (ref_encode r)=r.
Proof. intros F O. assert (U:NoDup Row.ref_fields) by (pose proof Row.fields_unique as X; inversion X; assumption).
 assert (C:forall f, In f Row.ref_fields -> Row.slice Row.ref_fields (ref_encode r) f=Row.parts r f)
 by (intros; apply Row.slices_inverse; auto using Row.parts_shaped).
 unfold ref_parse; repeat rewrite C by (simpl;tauto). destruct F as [B D]; destruct r; cbn in O; subst.
 cbn [Row.parts Row.scalar]; f_equal; apply Row.get_put;
 [apply (B Row.Offset)|apply (B Row.Allocation)|apply (B Row.Revision)|apply (B Row.PayloadLen)|apply (B Row.Kind)]. Qed.
Inductive guard := Virgin | Nonzero | AtMostParent | FitsFrame | ExpectedKind.
Definition guards := [Nonzero;AtMostParent;FitsFrame;Virgin;ExpectedKind].
Definition holds parent max expected r g := match g with Virgin => (Row.allocation r =? 1)%N
 | Nonzero => (0 <? Row.revision r)%N | AtMostParent => (Row.revision r <=? parent)%N
 | FitsFrame => (Row.payload_len r <=? max)%N | ExpectedKind => (Row.kind r =? expected)%N end.
Definition valid parent max expected r := Row.allocation r=1%N /\ (0<Row.revision r<=parent)%N /\
 (Row.payload_len r<=max)%N /\ Row.kind r=expected.
Lemma guards_exact p m k r : forallb (holds p m k r) guards=true <-> valid p m k r.
Proof. unfold valid,guards; cbn [forallb holds]; repeat rewrite Bool.andb_true_iff;
 repeat rewrite N.eqb_eq; rewrite N.ltb_lt; repeat rewrite N.leb_le; tauto. Qed.
Definition ref_decode p m k b := let r:=ref_parse b in
 if andb (length b =? Row.span Row.ref_fields) (forallb (holds p m k r) guards) then Some r else None.
Theorem ref_decode_exact p m k b r : ref_decode p m k b=Some r <->
 length b=Row.span Row.ref_fields /\ ref_parse b=r /\ valid p m k r.
Proof. unfold ref_decode; destruct (andb _ _) eqn:T.
 - apply Bool.andb_true_iff in T as [L A]. apply Nat.eqb_eq in L; apply guards_exact in A.
   split; [intros [= <-]; auto|intros [_ [<- _]]; reflexivity].
 - split; [discriminate|]. intros [L [<- A]]. apply guards_exact in A; apply Nat.eqb_eq in L.
   rewrite L,A in T; discriminate. Qed.

Definition volume_tag := 2%N.
Definition block := 4096%N.
Definition meta := 2%N.
Definition max_payload := N.of_nat Leaf.format1_payload.
Inductive capacity_test := Positive | Aligned.
Definition cap_checks := [Positive;Aligned].
Definition cap_pass n c := match c with Positive => (0 <? n)%N | Aligned => (n mod block =? 0)%N end.
Definition good_capacity n := forallb (cap_pass n) cap_checks.
Definition id_eq := list_eq_dec N.eq_dec.
Fixpoint increasing (a b:list N) := match a,b with
 | [],[] => false | [],_ => true | _,[] => false
 | x::xs,y::ys => if (x =? y)%N then increasing xs ys else (x <? y)%N end.
Inductive id_test := NotPool | Ordered.
Definition id_checks := [NotPool;Ordered].
Definition id_pass pool previous id c := match c with
 | NotPool => if id_eq pool id then false else true
 | Ordered => match previous with None => true | Some p => increasing p id end end.
Definition eligible pool previous id := forallb (id_pass pool previous id) id_checks.
Definition admit pool previous b := let e:=parse b in
 if andb (length b =? stride) (eligible pool previous (dataset e)) then Some e else None.
Definition volume_link parent e := if andb (tag e =? volume_tag)%N (good_capacity (capacity e)) then
 ref_decode parent max_payload meta (reference e) else None.
Definition lookup wanted es := find (fun e => if id_eq wanted (dataset e) then true else false) es.
Lemma strict_irrefl a : increasing a a=false.
Proof. induction a; simpl; auto; now rewrite N.eqb_refl. Qed.
Lemma strict_trans a b c : increasing a b=true -> increasing b c=true -> increasing a c=true.
Proof. revert b c; induction a as [|x a IH]; intros [|y b] [|z c]; simpl; try discriminate; auto.
 destruct (x=?y)%N eqn:X; destruct (y=?z)%N eqn:Y;
 [apply N.eqb_eq in X,Y; subst; rewrite N.eqb_refl;apply IH|apply N.eqb_eq in X; subst;rewrite Y;auto|
  apply N.eqb_eq in Y;subst;rewrite X;auto|].
 rewrite !N.ltb_lt; intros. assert ((x=?z)%N=false) as -> by (apply N.eqb_neq;lia). now apply N.ltb_lt;lia. Qed.
Fixpoint scan pool previous bs := match bs with [] => Some [] | b::tl =>
 match admit pool previous b with None => None | Some e => option_map (cons e) (scan pool (Some (dataset e)) tl) end end.
Lemma admit_exact pool prev b e : admit pool prev b=Some e <->
 length b=stride /\ parse b=e /\ pool<>dataset e /\ match prev with None=>True | Some p=>increasing p (dataset e)=true end.
Proof. assert (E: forall id, eligible pool prev id=true <-> pool<>id /\
 (match prev with None=>True | Some p=>increasing p id=true end)).
 { intro id; unfold eligible,id_checks; cbn [forallb id_pass]; repeat rewrite Bool.andb_true_iff; destruct (id_eq pool id); destruct prev; simpl; intuition congruence. }
 unfold admit; destruct (andb _ _) eqn:T.
 - apply Bool.andb_true_iff in T as [L A]; apply Nat.eqb_eq in L; apply E in A.
   split; [intros [= <-]; tauto|intros [_ [<- _]];reflexivity].
 - split; [discriminate|]. intros [L [<- A]]. apply E in A; apply Nat.eqb_eq in L. rewrite A,L in T;discriminate.
Qed.
Lemma scan_after p prev bs es : scan p prev bs=Some es -> forall id, prev=Some id -> forall e, In e es -> increasing id (dataset e)=true.
Proof. revert prev es; induction bs as [|b bs IH]; intros prev es H; simpl in H; [injection H as <-;simpl;tauto|].
 destruct (admit p prev b) as [a|] eqn:A; try discriminate. destruct (scan p (Some (dataset a)) bs) as [l|] eqn:T; simpl in H; try discriminate.
 injection H as <-; intros id -> e [<-|In]; apply admit_exact in A as [_ [_ [_ G]]]; auto.
 eapply strict_trans; [exact G|exact (IH _ _ T _ eq_refl e In)]. Qed.
Lemma scan_unique p prev bs es : scan p prev bs=Some es -> NoDup (map dataset es).
Proof. revert prev es; induction bs as [|b bs IH]; intros prev es H; simpl in H; [injection H as <-;constructor|].
 destruct (admit p prev b) as [a|] eqn:A; try discriminate. destruct (scan p (Some (dataset a)) bs) as [l|] eqn:T; simpl in H; try discriminate.
 injection H as <-; simpl; constructor; [|exact (IH _ _ T)]. intros InID; apply in_map_iff in InID as (e&E&I).
 pose proof (scan_after _ _ _ _ T _ eq_refl _ I) as X. rewrite E,strict_irrefl in X;discriminate. Qed.
Lemma unique_lookup es e : NoDup (map dataset es) -> In e es -> lookup (dataset e) es=Some e.
Proof. induction es as [|a es IH];simpl; [tauto|]. intros U [<-|I]; cbn [lookup find];
 destruct (id_eq _ _) as [X|X]; try reflexivity; try contradiction.
 - inversion U as [|? ? Not Dup]; subst. exfalso; apply Not. rewrite <- X; now apply in_map.
 - apply IH; [now inversion U|assumption]. Qed.
Definition recover_catalog max pool b := match Leaf.decode max 1 stride b with
 | Some bs => scan pool None bs | None => None end.
Theorem catalog_selection max pool b es e : recover_catalog max pool b=Some es -> In e es -> lookup (dataset e) es=Some e.
Proof. unfold recover_catalog; destruct (Leaf.decode _ _ _ _) eqn:E; try discriminate.
 intros H I. apply unique_lookup; auto; eapply scan_unique;exact H. Qed.
Theorem selected_link parent e r : volume_link parent e=Some r ->
 tag e=volume_tag /\ (0<capacity e)%N /\ (capacity e mod block=0)%N /\
 ref_parse (reference e)=r /\ valid parent max_payload meta r.
Proof. unfold volume_link,good_capacity. destruct (andb _ _) eqn:G; try discriminate.
 apply Bool.andb_true_iff in G as [T G]. cbn [cap_checks forallb cap_pass] in G; repeat rewrite Bool.andb_true_iff in G. destruct G as [C [B _]].
 apply N.eqb_eq in T,B; apply N.ltb_lt in C. intros H. apply ref_decode_exact in H. tauto. Qed.

(* The fetch contract is deliberately explicit: storage must check the full
   parent-derived key and digest. A map decoder alone cannot identify its owner. *)
Inductive object := VolumeMap | Other.
Record request := Q { owner:list N; obj:object; edge:Row.row }.
Definition recover_selected (fetch:request -> option (list N)) parent target es :=
 match lookup target es with None => None | Some e => match volume_link parent e with None => None | Some r =>
 match fetch (Q (dataset e) VolumeMap r) with None=>None | Some b =>
 Leaf.recover Leaf.format1_payload (Row.C None (Row.revision r) (capacity e) max_payload) b end end end.
Theorem catalog_to_resize fetch max pool catalog es e parent rs w : recover_catalog max pool catalog=Some es -> In e es ->
 recover_selected fetch parent (dataset e) es=Some rs -> exists r b,
 volume_link parent e=Some r /\ fetch (Q (dataset e) VolumeMap r)=Some b /\
 (Resize.step (N.to_nat max_payload) (N.to_nat (capacity e)) w (Recovery.last_entry rs)=Resize.Refuse <->
 Resize.crosses (N.to_nat max_payload) w (Recovery.entries rs)).
Proof. intros H I; unfold recover_selected; rewrite (catalog_selection _ _ _ _ _ H I).
 destruct (volume_link parent e) as [r|] eqn:R; try discriminate. destruct (fetch _) as [b|] eqn:B; try discriminate.
 intro P;exists r,b; split;auto;split;auto. destruct (Leaf.full_leaf_resize _ (Row.C None (Row.revision r) (capacity e) max_payload) _ _ w Leaf.format1_volume ltac:(vm_compute; reflexivity) P) as (?&_&_&_&F); exact F. Qed.

Definition volume_record id cap r := E volume_tag id cap (ref_encode r).
Lemma writer_link parent id cap r : Row.fits r -> Row.ordinal r=0%N -> valid parent max_payload meta r ->
 good_capacity cap=true -> volume_link parent (volume_record id cap r)=Some r.
Proof. intros F O V C. unfold volume_link,volume_record; cbn [tag capacity reference].
 rewrite N.eqb_refl,C. apply ref_decode_exact. split; [apply Row.pack_length,Row.parts_shaped;assumption|].
 split; auto using ref_roundtrip. Qed.
Inductive ordered_records pool : option (list N) -> list envelope -> Prop :=
 | empty prev : ordered_records pool prev []
 | more prev e es : fits e -> eligible pool prev (dataset e)=true -> ordered_records pool (Some (dataset e)) es -> ordered_records pool prev (e::es).
Lemma scan_writer pool prev es : ordered_records pool prev es -> scan pool prev (map encode es)=Some es.
Proof. induction 1; simpl; auto. unfold admit. rewrite parse_encode,encode_size by exact H.
 rewrite Nat.eqb_refl,H0; cbn [andb]. now rewrite IHordered_records. Qed.
Theorem catalog_writer_reader max pool es : Leaf.profile 1 stride max -> ordered_records pool None es ->
 length es <= Leaf.limit max stride -> recover_catalog max pool (Leaf.encode 1 stride (map encode es))=Some es.
Proof. intros P A L. assert (U: Leaf.uniform stride (map encode es)).
 { clear L. induction A; cbn [map];constructor;auto using encode_size. }
 unfold recover_catalog. rewrite Leaf.leaf_roundtrip by (rewrite ?length_map;assumption).
 now apply scan_writer. Qed.

(* The fetch law is a hypothesis, not a proof of disk reads. With it the
   selected frame cannot be a byte-identical map owned by another dataset. *)
Definition owner_checked (fetch:request -> option (list N)) (owner_at:N -> option (list N)) :=
 forall q b, fetch q=Some b -> owner_at (Row.offset (edge q))=Some (owner q).
Theorem no_cross_owner fetch owner_at max pool catalog es e parent rs :
 owner_checked fetch owner_at -> recover_catalog max pool catalog=Some es -> In e es ->
 recover_selected fetch parent (dataset e) es=Some rs -> exists r,
 volume_link parent e=Some r /\ owner_at (Row.offset r)=Some (dataset e).
Proof. intros Check Cat InE Got. destruct (catalog_to_resize _ _ _ _ _ _ _ _ 0 Cat InE Got) as (r&b&L&F&_).
 exists r; split; auto. exact (Check _ _ F). Qed.
