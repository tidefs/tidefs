(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Arith.PeanoNat NArith.NArith Lia.
Require Row Frame Catalog Leaf CrashFileView.
Import ListNotations.

Inductive role := Manifest | Directory | Inodes.
Definition tag t := match t with Manifest=>5 | Directory=>6 | Inodes=>7 end.
Definition ref_width := Row.span Row.ref_fields.
Definition stride t := match t with Manifest=>ref_width+ref_width | Directory=>272 | Inodes=>8+ref_width end.
Lemma profile t : Leaf.profile (tag t) (stride t) Leaf.format1_payload.
Proof. destruct t; unfold Leaf.profile; repeat split; apply Nat.ltb_lt || apply Nat.leb_le; vm_compute; reflexivity. Qed.
Definition prefix := [84;73;68;69;58;70;83;58;118;49;0;0;0;0;0]%N.
Definition object t := prefix++[N.of_nat (tag t)].
Definition key owner t rev := Frame.K Frame.Metadata (object t) rev 0 owner.
Definition decode_ref p := Catalog.ref_decode p Catalog.max_payload (Frame.code Frame.Metadata).
Definition fs_link parent e := if ((Catalog.tag e=?1) && (Catalog.capacity e=?0))%N%bool
 then decode_ref parent (Catalog.reference e) else None.
Definition table_parts {A} (row:list A) := (firstn ref_width row,skipn ref_width row).
Definition split_manifest parent bytes := match Leaf.decode Leaf.format1_payload (tag Manifest) (stride Manifest) bytes with
 | Some [r]=>let '(d,i):=table_parts r in match decode_ref parent d,decode_ref parent i with
 | Some dir,Some ino=>Some (dir,ino) | _,_=>None end | _=>None end.
Lemma manifest_pair_roundtrip parent d i : length d=ref_width -> length i=ref_width ->
 split_manifest parent (Leaf.encode (tag Manifest) (stride Manifest) [d++i])=
 match decode_ref parent d,decode_ref parent i with Some x,Some y=>Some (x,y) | _,_=>None end.
Proof. intros D I; unfold split_manifest. rewrite Leaf.leaf_roundtrip.
 - unfold table_parts. rewrite <-D; destruct (Catalog.cut d i) as [-> ->]; reflexivity.
 - apply profile.
 - constructor; [now rewrite length_app,D,I|constructor].
 - vm_compute; lia. Qed.
Lemma split_manifest_exact parent b d i : split_manifest parent b=Some (d,i) ->
 exists row, b=Leaf.encode (tag Manifest) (stride Manifest) [row] /\ length row=stride Manifest /\
 decode_ref parent (firstn ref_width row)=Some d /\ decode_ref parent (skipn ref_width row)=Some i.
Proof. unfold split_manifest,table_parts. destruct (Leaf.decode _ _ _ _) as [[|row [|? ?]]|] eqn:E; try discriminate.
 destruct (decode_ref parent (firstn ref_width row)) eqn:D; try discriminate; destruct (decode_ref parent (skipn ref_width row)) eqn:I; try discriminate.
 intros [= <- <-]; apply Leaf.leaf_exact in E as [-> [U _]]; [|apply profile].
 exists row; inversion U; auto. Qed.
Definition raw_name r := firstn (N.to_nat (Row.get (firstn 2 r))) (skipn 8 r).
Definition birth (r:list N) := Row.get (skipn 264 r).
Definition ino (r:list N) := Row.get (firstn 8 r).
Definition edge owner table i := CrashFileView.E owner (ino i) table (skipn 8 i).
Definition lookup owner table name dr ir := match find (fun r=>Frame.equal (raw_name r) name) dr with
 | None=>None | Some d=>option_map (edge owner table) (find (fun i=>(ino i=?birth d)%N) ir) end.
Lemma lookup_origin owner table name dr ir e : lookup owner table name dr ir=Some e ->
 exists d i, In d dr /\ In i ir /\ raw_name d=name /\ birth d=ino i /\ e=edge owner table i.
Proof. unfold lookup. destruct (find _ dr) as [d|] eqn:D; try discriminate.
 destruct (find _ ir) as [i|] eqn:I; intros [= <-]. apply find_some in D as [D M]; apply find_some in I as [I N].
 apply Frame.equal_true in M; apply N.eqb_eq in N. exists d,i; auto. Qed.

Section Disk.
Variables (hash:Frame.hash_fn) (raw:Frame.disk) (member:Frame.member) (size:N).
Definition request id t r := Frame.Ref (key id t (Row.revision r)) (N.to_nat (Row.payload_len r)) (Row.digest r).
Definition fetch id t r := Frame.read_frame hash raw member size member (Row.allocation r) (Row.offset r) (request id t r).
Definition leaf_rows id t r := match fetch id t r with Some b=>Leaf.decode Leaf.format1_payload (tag t) (stride t) b | _=>None end.
Definition tables id root := match fetch id Manifest root with Some b=>split_manifest (Row.revision root) b | _=>None end.
Definition resolve id root name := match tables id root with Some (dir,tab)=>
 match leaf_rows id Directory dir,leaf_rows id Inodes tab with Some ds,Some is_=>lookup id (Row.revision tab) name ds is_
 | _,_=>None end | _=>None end.
Definition selected catalog_bytes pool parent id name := match Catalog.recover_catalog Leaf.format1_payload pool catalog_bytes with
 | Some es=>match Catalog.lookup id es with Some env=>match fs_link parent env with Some root=>resolve id root name | _=>None end
 | _=>None end | _=>None end.
Lemma catalog_origin bytes pool parent id name e : selected bytes pool parent id name=Some e -> exists es env root,
 Catalog.recover_catalog Leaf.format1_payload pool bytes=Some es /\ In env es /\ Catalog.dataset env=id /\
 Catalog.tag env=1%N /\ Catalog.capacity env=0%N /\ decode_ref parent (Catalog.reference env)=Some root /\ resolve id root name=Some e.
Proof. unfold selected,Catalog.lookup,fs_link. destruct (Catalog.recover_catalog _ _ _) as [es|] eqn:C; try discriminate.
 destruct (find _ es) as [env|] eqn:F; try discriminate. destruct ((_ && _)%bool) eqn:G; try discriminate.
 destruct (decode_ref _ _) as [root|] eqn:R; try discriminate. intro E. apply find_some in F as [I F].
 destruct (Catalog.id_eq id (Catalog.dataset env)); try discriminate. apply Bool.andb_true_iff in G as [T Z].
 apply N.eqb_eq in T,Z. exists es,env,root; auto 9. Qed.
Theorem metadata_image id t r b : Frame.layout size -> Frame.typed (key id t (Row.revision r)) -> fetch id t r=Some b ->
 exists im, raw (Row.offset r)=Some im /\ im=Frame.image (key id t (Row.revision r)) b /\ hash im=Row.digest r.
Proof. intros L T F; unfold fetch in F. apply (Frame.member_read_exact _ _ _ _ _ _ _ (request id t r) _ L T) in F as (_&_&_&_&_&im&R&_&_&B&H); exists im;auto. Qed.
Theorem wrong_metadata_role id expected actual r b : expected<>actual -> Frame.typed (key id actual (Row.revision r)) ->
 length b<=Frame.maximum -> raw (Row.offset r)=Some (Frame.image (key id actual (Row.revision r)) b) -> fetch id expected r=None.
Proof. intros Ne T Len Raw. unfold fetch,Frame.read_frame; destruct (forallb _ _); [|reflexivity]. rewrite Raw.
 destruct (Frame.verify _ _ _) as [out|] eqn:E; [|reflexivity]. apply Frame.verify_checks in E as (_&_&Hdr&_).
 destruct (Frame.image_parts _ _ T Len) as [_ [Head _]]. rewrite Head in Hdr.
 assert (T':Frame.typed (key id expected (Row.revision r))) by (destruct actual,expected; exact T).
 apply (f_equal (fun h=>Frame.region h Frame.Object)) in Hdr; rewrite !Frame.header_part in Hdr by assumption.
 destruct actual,expected; cbn in Hdr; congruence. Qed.
Lemma rows_origin id t r rs : leaf_rows id t r=Some rs -> exists b, fetch id t r=Some b /\ b=Leaf.encode (tag t) (stride t) rs /\ Leaf.uniform (stride t) rs.
Proof. unfold leaf_rows; destruct (fetch _ _ _) as [b|] eqn:F; try discriminate. intro L. apply Leaf.leaf_exact in L as [-> [U _]];
 [eexists; auto|apply profile]. Qed.
Theorem selected_inode_origin bytes pool parent id name e : selected bytes pool parent id name=Some e ->
 exists es env root manifest dir tab ds is_ d i, Catalog.recover_catalog Leaf.format1_payload pool bytes=Some es /\ In env es /\
 Catalog.dataset env=id /\ Catalog.tag env=1%N /\ Catalog.capacity env=0%N /\ decode_ref parent (Catalog.reference env)=Some root /\
 fetch id Manifest root=Some manifest /\ split_manifest (Row.revision root) manifest=Some (dir,tab) /\
 fetch id Directory dir=Some (Leaf.encode (tag Directory) (stride Directory) ds) /\
 fetch id Inodes tab=Some (Leaf.encode (tag Inodes) (stride Inodes) is_) /\
 In d ds /\ In i is_ /\ raw_name d=name /\ birth d=ino i /\ e=edge id (Row.revision tab) i.
Proof. intro S; apply catalog_origin in S as (es&env&root&C&I&ID&T&Z&R&V). unfold resolve,tables in V.
 destruct (fetch _ _ root) as [b|] eqn:M; try discriminate. destruct (split_manifest _ _) as [[dir tab]|] eqn:P; try discriminate.
 destruct (leaf_rows _ Directory _) as [ds|] eqn:D; try discriminate. destruct (leaf_rows _ Inodes _) as [is_|] eqn:F; try discriminate.
 apply lookup_origin in V as (d&i&Id&Ii&N&B&E). apply rows_origin in D as (?&D&->&_); apply rows_origin in F as (?&F&->&_).
 exists es,env,root,b,dir,tab,ds,is_,d,i;repeat split; assumption. Qed.
End Disk.

(* The catalog payload and its own revision are supplied by the selected
   root walk. An unreachable append suffix cannot redirect this lookup. *)
Definition catalog_root bytes pool parent id := match Catalog.recover_catalog Leaf.format1_payload pool bytes with
 | Some es=>match Catalog.lookup id es with Some env=>fs_link parent env | _=>None end | _=>None end.
Lemma selected_root hash raw m sz bytes pool parent id name : selected hash raw m sz bytes pool parent id name=
 match catalog_root bytes pool parent id with Some root=>resolve hash raw m sz id root name | _=>None end.
Proof. unfold selected,catalog_root; destruct (Catalog.recover_catalog _ _ _) as [es|]; [destruct (Catalog.lookup _ es)|];reflexivity. Qed.
Definition spine_closed hash raw m sz bytes pool parent id lim := forall root,catalog_root bytes pool parent id=Some root ->
 (Row.offset root<lim)%N /\ forall d i,tables hash raw m sz id root=Some (d,i) -> (Row.offset d<lim /\ Row.offset i<lim)%N.
Lemma prefix_fetch hash old tail m sz id t r lim : (Row.offset r<lim)%N ->
 fetch hash (CrashFileView.overlay old tail lim) m sz id t r=fetch hash old m sz id t r.
Proof. intro L. unfold fetch,Frame.read_frame,CrashFileView.overlay; rewrite (proj2 (N.ltb_lt _ _) L); reflexivity. Qed.
Theorem selected_prefix hash old tail m sz bytes pool parent id name lim : spine_closed hash old m sz bytes pool parent id lim ->
 selected hash (CrashFileView.overlay old tail lim) m sz bytes pool parent id name=selected hash old m sz bytes pool parent id name.
Proof. intro Closed; rewrite !selected_root. destruct (catalog_root _ _ _ _) as [r|] eqn:C; [|reflexivity].
 destruct (Closed _ C) as [R B]. assert (T:tables hash (CrashFileView.overlay old tail lim) m sz id r=tables hash old m sz id r).
 { unfold tables; rewrite prefix_fetch by exact R; reflexivity. }
 unfold resolve; rewrite T. destruct (tables hash old m sz id r) as [[d i]|] eqn:P; [|reflexivity]. destruct (B _ _ eq_refl) as [D I].
 unfold leaf_rows; rewrite !prefix_fetch by assumption; reflexivity. Qed.
Definition named hash raw m sz bytes pool parent id name off n := match selected hash raw m sz bytes pool parent id name with
 | Some e=>CrashFileView.observe hash m sz raw e off n | None=>None end.
Corollary old_name_and_bytes hash old tail m sz bytes pool parent id name lim off n : spine_closed hash old m sz bytes pool parent id lim ->
 (forall e,selected hash old m sz bytes pool parent id name=Some e -> CrashFileView.old_closed hash m sz old lim e) ->
 named hash (CrashFileView.overlay old tail lim) m sz bytes pool parent id name off n=named hash old m sz bytes pool parent id name off n.
Proof. intros Spine B; unfold named; rewrite selected_prefix by exact Spine. destruct (selected hash old _ _ _ _ _ _ _) eqn:E;
 [apply CrashFileView.suffix_invisible;apply B;reflexivity|reflexivity]. Qed.
