(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat NArith Lia.
Require Row Catalog Frame Leaf Names Inodes.
Import ListNotations.
Local Open Scope bool_scope.

Inductive role := Root | Directory | Table.
Definition tag r := match r with Root=>5 | Directory=>Names.tree_tag | Table=>Inodes.tree_tag end.
Definition prefix := [84;73;68;69;58;70;83;58;118;49]%N.
Definition object r := prefix ++ repeat 0%N 5 ++ [N.of_nat (tag r)].
Definition key owner r version := Frame.K Frame.Metadata (object r) version 0 owner.
Definition ref owner r p := Frame.Ref (key owner r (Row.revision p)) (N.to_nat (Row.payload_len p)) (Row.digest p).
Definition fetch hash (raw:Frame.disk) member size owner r p := Frame.read_frame hash raw member size member
 (Row.allocation p) (Row.offset p) (ref owner r p).
Lemma role_unique a b : object a=object b -> a=b. Proof. destruct a,b;cbn;congruence. Qed.
Lemma well_typed id r p : length id=16 -> (Row.revision p<Row.bound 8)%N -> Frame.typed (Frame.identity (ref id r p)).
Proof. intros I V;unfold Frame.typed;cbn [ref Frame.identity key Frame.owner Frame.object Frame.version Frame.ordinal];repeat split;auto. Qed.

Definition width:=Row.span Row.ref_fields. Definition stride:=width+width.
Record pair := Pair { dir:Row.row; table:Row.row }.
Definition sides := [Directory;Table].
Definition encode p := Leaf.encode (tag Root) stride [Catalog.ref_encode (dir p)++Catalog.ref_encode (table p)].
Definition edge parent := Catalog.ref_decode parent Catalog.max_payload (Frame.code Frame.Metadata).
Definition decode parent bytes := match Leaf.decode Frame.maximum (tag Root) stride bytes with Some [row]=>
 match edge parent (firstn width row),edge parent (skipn width row) with Some d,Some t=>Some (Pair d t)|_,_=>None end | _=>None end.
Definition usable g p := Row.fits p /\ Row.ordinal p=0%N /\ Catalog.valid g Catalog.max_payload (Frame.code Frame.Metadata) p.
Lemma edge_inverse g p : usable g p -> edge g (Catalog.ref_encode p)=Some p.
Proof. intros (F&O&V);apply Catalog.ref_decode_exact;split;[apply Row.pack_length,Row.parts_shaped;assumption|split;[apply Catalog.ref_roundtrip|];assumption]. Qed.
Lemma profile : Leaf.profile (tag Root) stride Frame.maximum.
Proof. unfold Leaf.profile;repeat split;first [apply Nat.ltb_lt;reflexivity|apply Nat.leb_le;reflexivity]. Qed.
Theorem manifest_inverse g p : usable g (dir p) -> usable g (table p) -> decode g (encode p)=Some p.
Proof. destruct p as [d t];cbn [dir table];intros D T;unfold decode,encode;cbn [dir table].
 assert (L:forall p,usable g p->length (Catalog.ref_encode p)=width) by (intros p [F _];apply Row.pack_length,Row.parts_shaped;exact F).
 rewrite Leaf.leaf_roundtrip;[|exact profile|unfold Leaf.uniform;constructor;[rewrite length_app,(L d D),(L t T);reflexivity|constructor]|apply Nat.leb_le;reflexivity].
 destruct (Catalog.cut (Catalog.ref_encode d) (Catalog.ref_encode t)) as [H K]. rewrite (L d D) in H,K;now rewrite H,K,!edge_inverse by assumption. Qed.
Theorem manifest_exact g b p : decode g b=Some p <-> exists row,
 b=Leaf.encode (tag Root) stride [row] /\ length row=stride /\ edge g (firstn width row)=Some (dir p) /\ edge g (skipn width row)=Some (table p).
Proof. destruct p as [d t];cbn [dir table];split.
 - unfold decode;destruct (Leaf.decode _ _ _ _) as [[|row [|extra rest]]|] eqn:H;try discriminate.
   destruct (edge _ (firstn _ _)) as [x|] eqn:X;try discriminate;destruct (edge _ (skipn _ _)) as [y|] eqn:Y;try discriminate.
   intros [= <- <-];apply (Leaf.leaf_exact _ _ _ _ _ profile) in H as [B [U _]];inversion U;subst;exists row;auto.
 - intros (row&->&Len&D&T);unfold decode;rewrite Leaf.leaf_roundtrip;[now rewrite D,T|exact profile|unfold Leaf.uniform;auto using Forall_cons,Forall_nil|apply Nat.leb_le;reflexivity]. Qed.
Definition catalog_tag:=1%N. Definition geometry:=0%N.
Definition catalog_edge g e := if ((Catalog.tag e=?catalog_tag) && (Catalog.capacity e=?geometry))%N then edge g (Catalog.reference e) else None.
Lemma catalog_edge_exact g e m : catalog_edge g e=Some m <-> Catalog.tag e=catalog_tag /\ Catalog.capacity e=geometry /\ edge g (Catalog.reference e)=Some m.
Proof. unfold catalog_edge;destruct (_ && _) eqn:G;[apply Bool.andb_true_iff in G as [T C];apply N.eqb_eq in T,C;intuition|split;[discriminate|intros [T [C _]];rewrite T,C,!N.eqb_refl in G;discriminate]]. Qed.

(* Only fixed role keys may fetch these three byte strings. Parent revisions
   are supplied by the actual referring edge, not by the pool's current tip. *)
Definition recover (get:list N->role->Row.row->option (list N)) f g e := let id:=Catalog.dataset e in
 match catalog_edge g e with None=>None|Some m=>match get id Root m with None=>None|Some root=>
 match decode (Row.revision m) root with None=>None|Some p=>match get id Directory (dir p),get id Table (table p) with
 | Some d,Some t=>Inodes.recover (Row.revision (dir p)) (Row.revision (table p)) f d t | _,_=>None end end end end.
Theorem graph get f g e ns es : recover get f g e=Some (ns,es) -> exists m b p d t,
 catalog_edge g e=Some m /\ get (Catalog.dataset e) Root m=Some b /\ decode (Row.revision m) b=Some p /\
 get (Catalog.dataset e) Directory (dir p)=Some d /\ get (Catalog.dataset e) Table (table p)=Some t /\ Inodes.enumeration ns (map Inodes.birth es) /\ Forall (fun i=>f i=true) es.
Proof. unfold recover;destruct (catalog_edge _ _) as [m|] eqn:M;try discriminate;destruct (get _ Root _) as [b|] eqn:B;try discriminate;
 destruct (decode _ _) as [p|] eqn:P;try discriminate;destruct (get _ Directory _) as [d|] eqn:D;try discriminate;destruct (get _ Table _) as [t|] eqn:T;try discriminate.
 intro H;apply Inodes.recovered_exact in H;exists m,b,p,d,t;intuition. Qed.
Theorem observed_edge hash raw member size id r p payload : Frame.layout size -> length id=16 -> (Row.revision p<Row.bound 8)%N ->
 fetch hash raw member size id r p=Some payload -> exists bytes,raw (Row.offset p)=Some bytes /\
 bytes=Frame.image (key id r (Row.revision p)) payload /\ hash bytes=Row.digest p.
Proof. intros L I V H;unfold fetch in H;apply (Frame.member_read_exact _ _ _ _ _ _ _ _ _ L (well_typed _ _ _ I V)) in H as (_&_&_&_&_&b&B&_&_&Img&Digest);exists b;auto. Qed.
Theorem unambiguous_edge hash bytes id id' r r' p p' v v' : length id=16 -> length id'=16 ->
 (Row.revision p<Row.bound 8)%N -> (Row.revision p'<Row.bound 8)%N ->
 Frame.verify hash (ref id r p) bytes=Some v -> Frame.verify hash (ref id' r' p') bytes=Some v' -> id=id' /\ r=r'.
Proof. intros I J P Q V W. pose proof (well_typed id r p I P) as T;pose proof (well_typed id' r' p' J Q) as U.
 pose proof (Frame.accepted_field _ _ _ _ Frame.Object T V);pose proof (Frame.accepted_field _ _ _ _ Frame.Object U W);
 pose proof (Frame.accepted_field _ _ _ _ Frame.Dataset T V);pose proof (Frame.accepted_field _ _ _ _ Frame.Dataset U W).
 cbn [Frame.part ref Frame.identity key Frame.object Frame.owner] in *;split;[congruence|apply role_unique;congruence]. Qed.

Definition select_side (p:pair) r := match r with Directory=>dir p | Table=>table p | Root=>dir p end.
Lemma rendered_layout p : Leaf.encode (tag Root) stride [flat_map (fun r=>Catalog.ref_encode (select_side p r)) sides]=encode p.
Proof. unfold sides;cbn [flat_map select_side];now rewrite app_nil_r. Qed.
Record placement := At { device:Frame.member; identity:Frame.key; location:Row.row }.
Definition belongs m id g r p := device p=m /\ identity p=key id r (Row.revision (location p)) /\ usable g (location p).
Definition key_eq_dec (a b:Frame.key) : {a=b}+{a<>b}.
Proof. decide equality;apply list_eq_dec || apply N.eq_dec || decide equality;apply N.eq_dec. Defined.
Definition checks m id g r p := Frame.same_member m (device p) &&
 (if key_eq_dec (identity p) (key id r (Row.revision (location p))) then true else false) &&
 forallb (Catalog.holds g Catalog.max_payload (Frame.code Frame.Metadata) (location p)) Catalog.guards.
Lemma checks_exact m id g r p : checks m id g r p=true <-> device p=m /\ identity p=key id r (Row.revision (location p)) /\ Catalog.valid g Catalog.max_payload (Frame.code Frame.Metadata) (location p).
Proof. unfold checks;rewrite !Bool.andb_true_iff,Frame.same_member_exact,Catalog.guards_exact;destruct (key_eq_dec _ _);intuition congruence. Qed.
Definition pack m id g d t := if checks m id g Directory d && checks m id g Table t && negb (Row.offset (location d)=?Row.offset (location t))%N
 then Some (encode (Pair (location d) (location t))) else None.
Theorem writer_roles m id g d t : belongs m id g Directory d -> belongs m id g Table t ->
 Row.offset (location d)<>Row.offset (location t) -> exists bytes, pack m id g d t=Some bytes /\
 decode g bytes=Some (Pair (location d) (location t)).
Proof. intros (D&K&U) (T&J&V) O;unfold pack;rewrite (proj2 (checks_exact _ _ _ _ _) (conj D (conj K (proj2 (proj2 U))))),
 (proj2 (checks_exact _ _ _ _ _) (conj T (conj J (proj2 (proj2 V))))),(proj2 (N.eqb_neq _ _) O);cbn [negb andb];eexists;split;[reflexivity|now apply manifest_inverse]. Qed.
Theorem pack_accepts m id g d t b : pack m id g d t=Some b -> checks m id g Directory d=true /\ checks m id g Table t=true /\ Row.offset (location d)<>Row.offset (location t).
Proof. unfold pack;destruct (_ && _) eqn:G;try discriminate;intros _;repeat rewrite Bool.andb_true_iff in G;rewrite Bool.negb_true_iff,N.eqb_neq in G;tauto. Qed.

Lemma fetched_verified hash raw member size id r p payload : fetch hash raw member size id r p=Some payload ->
 exists b,raw (Row.offset p)=Some b /\ Frame.verify hash (ref id r p) b=Some payload.
Proof. unfold fetch,Frame.read_frame;destruct (forallb _ _);try discriminate;destruct (raw _) as [b|] eqn:R;try discriminate;intro V;exists b;auto. Qed.
Theorem distinct_children hash raw member size id p d t : length id=16 ->
 (Row.revision (dir p)<Row.bound 8)%N -> (Row.revision (table p)<Row.bound 8)%N ->
 fetch hash raw member size id Directory (dir p)=Some d -> fetch hash raw member size id Table (table p)=Some t ->
 Row.offset (dir p)<>Row.offset (table p).
Proof. intros I A B D T Same. apply fetched_verified in D as [x [X V]], T as [y [Y W]].
 rewrite Same,Y in X;inversion X;subst. destruct (unambiguous_edge _ _ _ _ _ _ _ _ _ _ I I A B V W) as [_ Impossible];discriminate. Qed.
Corollary catalog_graph get f pool bytes entries e g ns es : Catalog.recover_catalog Frame.maximum pool bytes=Some entries ->
 In e entries -> recover get f g e=Some (ns,es) -> Catalog.lookup (Catalog.dataset e) entries=Some e /\
 exists m b p d t,Catalog.tag e=catalog_tag /\ Catalog.capacity e=geometry /\ get (Catalog.dataset e) Root m=Some b /\ decode (Row.revision m) b=Some p /\
 get (Catalog.dataset e) Directory (dir p)=Some d /\ get (Catalog.dataset e) Table (table p)=Some t /\ Inodes.enumeration ns (map Inodes.birth es).
Proof. intros C I R;split;[eapply Catalog.catalog_selection;eassumption|].
 destruct (graph _ _ _ _ _ _ R) as (m&b&p&d&t&M&B&P&D&T&Cover&_);apply catalog_edge_exact in M as [K [G _]];exists m,b,p,d,t;intuition. Qed.
