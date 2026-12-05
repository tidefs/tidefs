(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Bool.Bool.
Require HardLink Rename.
Import ListNotations.
Inductive side := Left | Right.
Definition opposite s := match s with Left=>Right | Right=>Left end.
Definition at_side {A} (l r:A) s := match s with Left=>l|Right=>r end.
Definition both f := f Left && f Right.
Definition key q rows := option_map snd (FileBirth.named q rows).
Section Request.
Variables (left right:list N) (left_id right_id:N).
Local Abbreviation name := (at_side left right).
Local Abbreviation ino := (at_side left_id right_id).
Definition apart rows := FileBirth.rest right (FileBirth.rest left rows).
Definition bound q n rows := match key q rows with Some k=>(k=?n)%N | _=>false end.
Definition swap a b := negb (left_id=?right_id)%N &&
 both (fun s=>bound (name s) (ino s) a && bound (name s) (ino (opposite s)) b) &&
 (if list_eq_dec FileBirth.eqbind (apart a) (apart b) then true else false).
Lemma bound_key q n a : bound q n a=true <-> key q a=Some n.
Proof. unfold bound;destruct (key q a);[rewrite N.eqb_eq|];intuition congruence. Qed.
Lemma endpoints a b : swap a b=true -> left_id<>right_id /\ forall s,key (name s) a=Some(ino s) /\ key (name s) b=Some(ino(opposite s)).
Proof. unfold swap,both;rewrite !andb_true_iff,negb_true_iff,N.eqb_neq,!bound_key;intros [[D [L R]] _];split;auto;destruct s;auto. Qed.
Lemma unaffected a b q : swap a b=true -> q<>left -> q<>right -> key q a=key q b.
Proof. unfold swap;rewrite andb_true_iff;intros [_ H] A B;destruct (list_eq_dec _ _ _) as [E|];try discriminate;apply (f_equal (FileBirth.named q)) in E;unfold apart in E;rewrite !FileBirth.other_name in E by auto;unfold key;now rewrite E. Qed.
Theorem refines_stage a b : swap a b=true -> forall q,key q b=Rename.stage (list_eq_dec N.eq_dec) Rename.Swap (fun k=>key k a) left right q.
Proof. intro H;pose proof (endpoints _ _ H) as [D P];pose proof (P Left) as [A B];pose proof (P Right) as [C E];cbn in A,B,C,E;assert (Ne:left<>right) by congruence;intro q;cbn [Rename.stage];unfold Rename.put;destruct (list_eq_dec N.eq_dec q right), (list_eq_dec N.eq_dec q left);subst;try congruence;symmetry;eapply unaffected;eauto. Qed.
Variables (hash:Frame.hash_fn) (disk:Frame.disk) (ctx:RootHeader.context) (size:N) (id:list N)
 (eqp:forall x y:FilesystemTrace.placement,{x=y}+{x<>y}) (eqv:forall x y:CrashFileView.view,{x=y}+{x<>y})
 (place:side->FilesystemTrace.placement) (file:side->CrashFileView.view).
Local Abbreviation part := (FileBirth.part_at hash disk ctx size id).
Local Abbreviation names p := (FileBirth.names (FileBirth.ds p)).
Local Abbreviation lookup := (FileBirth.lookup id).
Local Abbreviation whole := (FileEditBytes.whole hash disk ctx size).
Definition read_side s a := match lookup (name s) a with Some e=>if (CrashFileView.inode e=?ino s)%N && FileEditReceipt.observed hash disk ctx size eqp eqv (place s) (file s) e then whole e else None|_=>None end.
Definition compare a b := if FileEditScope.row_eq (FileBirth.tab a) (FileBirth.tab b) then if list_eq_dec (list_eq_dec N.eq_dec) (FileBirth.ir a) (FileBirth.ir b) then swap (names a) (names b) else false else false.
Lemma same_edge a b x y : FileBirth.tab a=FileBirth.tab b -> FileBirth.ir a=FileBirth.ir b -> key x (names a)=key y (names b) -> lookup x a=lookup y b.
Proof. intros T I;rewrite !HardLink.lookup_bindings;unfold HardLink.from_bindings,key;destruct (FileBirth.named x _) as [[q n]|],(FileBirth.named y _) as [[r k]|];cbn;intros H;try discriminate;inversion H;congruence. Qed.
Lemma cross a b : compare a b=true -> (forall s,lookup (name s) a=lookup (name(opposite s)) b) /\ forall q,q<>left -> q<>right -> lookup q a=lookup q b.
Proof. unfold compare;destruct (FileEditScope.row_eq _ _);try discriminate;destruct (list_eq_dec _ _ _);try discriminate;intro S;pose proof (endpoints _ _ S) as [_ P];split.
 - intro s;apply same_edge;auto;destruct s;[pose proof (P Left) as [AL BL];pose proof (P Right) as [AR BR]|pose proof (P Right) as [AR BR];pose proof (P Left) as [AL BL]];cbn in *;congruence.
 - intros;apply same_edge;auto;eapply unaffected;eauto. Qed.
Definition check old tip := if VolumePeers.peers hash disk size ctx id (RootCatalog.roots old) (RootCatalog.roots tip) then match part old,part tip with Some a,Some b=>if compare a b then match read_side Left a,read_side Right a with Some l,Some r=>Some(l,r)|_,_=>None end else None|_,_=>None end else None.
Theorem checked old tip l r : check old tip=Some(l,r) -> exists a b,part old=Some a /\ part tip=Some b /\ compare a b=true /\ forall s,exists e,lookup (name s) a=Some e /\ lookup (name(opposite s)) b=Some e /\ CrashFileView.inode e=ino s /\ whole e=Some(at_side l r s).
Proof. unfold check;destruct (VolumePeers.peers _ _ _ _ _ _ _),(part old) as [a|],(part tip) as [b|];try discriminate;destruct (compare a b) eqn:C;try discriminate;destruct (read_side Left a) eqn:L,(read_side Right a) eqn:R;try discriminate;intros [= <- <-];exists a,b;repeat split;auto;intro s;assert (V:read_side s a=Some(at_side l0 l1 s)) by (destruct s;assumption);unfold read_side in V;destruct (lookup (name s) a) as [e|] eqn:E;try discriminate;destruct (_ && _) eqn:G;try discriminate;apply andb_true_iff in G as [K _];apply N.eqb_eq in K;exists e;repeat split;auto;rewrite <-(proj1 (cross _ _ C) s);exact E. Qed.
Theorem no_labels old tip : (exists s,forall a,part old=Some a -> read_side s a=None) -> (match check old tip with None=>[]|_=>[tt] end)=[].
Proof. intros [s Bad];unfold check;destruct (VolumePeers.peers _ _ _ _ _ _ _),(part old) as [a|] eqn:A,(part tip) as [b|];auto;destruct (compare a b);auto;specialize (Bad a eq_refl);destruct s;rewrite Bad;[reflexivity|destruct (read_side Left a);reflexivity]. Qed.
Variables (eqk:forall x y:Frame.key,{x=y}+{x<>y}) (eqc:forall x y:list N*nat,{x=y}+{x<>y}) (links:RetainedSelection.descriptor->RetainedSelection.descriptor->bool) (even:bool) (p b x y:RootCatalog.slot) (old:RootCatalog.record) (roots:RootReferences.roots) (stamp:RootHeader.octets) (cursor:N).
Local Abbreviation tip := (TakeoverReceipt.successor old roots stamp).
Local Abbreviation valid := (PoolTrace.validate hash disk ctx size LinkedRows.gate eqp eqk eqc).
Local Abbreviation owned := (TakeoverReceipt.owner hash disk ctx size LinkedRows.gate eqp eqk eqc (fun _=>true) links (VolumeCut.version tip) even p b x y old roots stamp cursor).
Definition receipt := match owned with Some _=>check old tip|_=>None end.
Theorem acknowledged l r : VolumeCut.version old<VolumeCut.version tip -> receipt=Some(l,r) -> TakeoverReceipt.mirror p b=Some old /\ TakeoverReceipt.mirror x y=Some tip /\ Frontier.read_root hash disk ctx size roots=Some cursor /\ exists v,SelectedFile.recover hash disk ctx size valid [old;tip]=Some v /\ forall s,exists e,SelectedFile.edge hash disk ctx size v id (name(opposite s))=Some e /\ CrashFileView.inode e=ino s /\ forall off count,SelectedFile.read hash disk ctx size valid [old;tip] (RootHeader.generation (RootCatalog.head tip)) id (name(opposite s)) off count=Some(SparseRead.slice off count (at_side l r s)).
Proof. intro G;unfold receipt;destruct owned as [es|] eqn:O;try discriminate;intro C;apply checked in C as (a&d&A&T&_&Both);pose proof O as L;apply (TakeoverReceipt.owner_graph _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ G) in L as (Cat&Fr&_);apply (TakeoverReceipt.owner_exact _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ G) in O as (P&Q&_&R);apply TakeoverGraph.reviewed_catalog in R as (v&R&Source&_&_&_&->);repeat split;auto;exists v;split;auto;intro s;destruct (Both s) as (e&_&B&N&W);assert (K:SelectedFile.edge hash disk ctx size v id (name(opposite s))=Some e) by (rewrite (FileBirth.resolved _ _ _ _ _ _ _ _ _ Source Cat T);exact B);exists e;repeat split;auto;intros;unfold SelectedFile.read;rewrite R,Source,N.leb_refl,K;now apply FileEditBytes.whole_range. Qed.
Theorem peers l r es fs : receipt=Some(l,r) -> RootCatalog.load hash disk size ctx (RootCatalog.roots old)=Some es -> RootCatalog.load hash disk size ctx roots=Some fs -> forall peer,peer<>id -> Catalog.lookup peer es=Catalog.lookup peer fs.
Proof. unfold receipt,check;destruct owned;try discriminate;destruct (VolumePeers.peers _ _ _ _ _ _ _) eqn:P;try discriminate;intros _;eapply VolumePeers.peer_roots;exact P. Qed.
End Request.
