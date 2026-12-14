// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Compile against installed provider headers only. No fallback ABI layout.
#include <infiniband/verbs.h>
#include <stdint.h>
#include <errno.h>
#include <stdlib.h>
#include <string.h>

struct stage {
    struct ibv_context *ctx;
    struct ibv_pd *pd;
    struct ibv_cq *cq;
    struct ibv_qp *qp;
    struct ibv_mr *mr;
    struct ibv_port_attr port;
    union ibv_gid gid;
    uint8_t gid_index;
    uint8_t bytes[4096];
};
// Only invoked on an idle endpoint with no posted WR. Any failed teardown
// leaves the remaining dependencies (including the storage) intact.
int tds_close(struct stage *s) {
    if (s->qp && ibv_destroy_qp(s->qp)) return -1;
    if (s->cq && ibv_destroy_cq(s->cq)) return -1;
    if (s->mr && ibv_dereg_mr(s->mr)) return -1;
    if (s->pd && ibv_dealloc_pd(s->pd)) return -1;
    if (s->ctx && ibv_close_device(s->ctx)) return -1;
    free(s);
    return 0;
}
static int select_gid(struct stage *s, const uint8_t *expected) {
    if (!expected) return ibv_query_gid(s->ctx, 1, 0, &s->gid) ? EIO : 0;
    if (s->port.link_layer != IBV_LINK_LAYER_ETHERNET) return EOPNOTSUPP;
    // The address vector can represent only an eight-bit local index.
    for (int i = 0; i < s->port.gid_tbl_len && i <= UINT8_MAX; ++i) {
        union ibv_gid candidate;
        if (!ibv_query_gid(s->ctx, 1, i, &candidate) &&
            !memcmp(candidate.raw, expected, sizeof(candidate.raw))) {
            s->gid = candidate;
            s->gid_index = (uint8_t)i;
            return 0;
        }
    }
    return EADDRNOTAVAIL;
}
int tds_open(struct stage **out, int *retained, const uint8_t *gid) {
    int n = 0, error = EIO;
    *out = NULL;
    *retained = 0;
    struct ibv_device **list = ibv_get_device_list(&n);
    if (!list) return errno ? errno : EIO;
    if (n == 0) { ibv_free_device_list(list); return ENODEV; }
    struct stage *s = calloc(1, sizeof(*s));
    if (!s) { ibv_free_device_list(list); return ENOMEM; }
    s->ctx = ibv_open_device(list[0]);
    ibv_free_device_list(list);
    if (!s->ctx || ibv_query_port(s->ctx, 1, &s->port) || s->port.state != IBV_PORT_ACTIVE) goto fail;
    error = select_gid(s, gid);
    if (error) goto fail;
    error = EIO;
    if (!(s->pd = ibv_alloc_pd(s->ctx))) goto fail;
    // Capture the registration failure before dismantling the idle endpoint.
    // Some providers need not set errno; do not report an earlier call's error.
    errno = 0;
    if (!(s->mr = ibv_reg_mr(s->pd, s->bytes, sizeof(s->bytes), IBV_ACCESS_LOCAL_WRITE))) {
        if (errno) error = errno;
        goto fail;
    }
    if (!(s->cq = ibv_create_cq(s->ctx, 2, NULL, NULL, 0))) goto fail;
    struct ibv_qp_init_attr q = {0};
    q.qp_type = IBV_QPT_RC;
    q.send_cq = q.recv_cq = s->cq;
    q.cap.max_send_wr = q.cap.max_recv_wr = q.cap.max_send_sge = q.cap.max_recv_sge = 1;
    if (!(s->qp = ibv_create_qp(s->pd, &q))) goto fail;
    struct ibv_qp_attr a = {0};
    a.qp_state = IBV_QPS_INIT;
    a.port_num = 1;
    if (ibv_modify_qp(s->qp, &a, IBV_QP_STATE|IBV_QP_PORT|IBV_QP_PKEY_INDEX|IBV_QP_ACCESS_FLAGS)) goto fail;
    *out = s;
    return 0;
fail:
    *retained = tds_close(s) != 0;
    return error;
}
// The private Rust caller validates the authenticated descriptor. No remote
// address, memory key, access right or arbitrary port comes through this ABI.
int tds_gid(struct stage *s, uint8_t gid[16]) {
    if (s->port.link_layer != IBV_LINK_LAYER_ETHERNET) return EOPNOTSUPP;
    memcpy(gid, s->gid.raw, 16); return 0;
}
static int route(struct stage *s, const union ibv_gid *gid, uint16_t lid,
                 uint32_t qpn, uint32_t rx_psn, uint32_t tx_psn, enum ibv_mtu mtu,
                 int *retry_init) {
    struct ibv_qp_attr a = {0};
    a.qp_state = IBV_QPS_RTR; a.path_mtu = mtu;
    a.dest_qp_num = qpn; a.rq_psn = rx_psn; a.min_rnr_timer = 12;
    a.ah_attr.port_num = 1; a.ah_attr.dlid = lid;
    if (s->port.link_layer != IBV_LINK_LAYER_INFINIBAND) {
        a.ah_attr.is_global = 1; a.ah_attr.grh.dgid = *gid;
        a.ah_attr.grh.sgid_index = s->gid_index;
        a.ah_attr.grh.hop_limit = 1;
    }
    int rc = ibv_modify_qp(s->qp, &a, IBV_QP_STATE|IBV_QP_AV|IBV_QP_PATH_MTU|IBV_QP_DEST_QPN|IBV_QP_RQ_PSN|IBV_QP_MAX_DEST_RD_ATOMIC|IBV_QP_MIN_RNR_TIMER);
    if (rc) {
        // A failed state transition does not establish that it can be repeated.
        if (rc == ENETUNREACH && retry_init) {
            struct ibv_qp_init_attr initial = {0};
            *retry_init = !ibv_query_qp(s->qp, &a, IBV_QP_STATE, &initial) &&
                          a.qp_state == IBV_QPS_INIT;
        }
        return rc;
    }
    memset(&a, 0, sizeof(a));
    a.qp_state = IBV_QPS_RTS;
    a.timeout = 14; a.retry_cnt = 4; a.rnr_retry = 4;
    a.sq_psn = tx_psn;
    return ibv_modify_qp(s->qp, &a, IBV_QP_STATE|IBV_QP_TIMEOUT|IBV_QP_RETRY_CNT|IBV_QP_RNR_RETRY|IBV_QP_SQ_PSN|IBV_QP_MAX_QP_RD_ATOMIC);
}
int tds_pair(struct stage *s, struct stage *peer) {
    return route(s, &peer->gid, peer->port.lid, peer->qp->qp_num, peer->qp->qp_num & 0xffffff,
                 s->qp->qp_num & 0xffffff, s->port.active_mtu < peer->port.active_mtu ? s->port.active_mtu : peer->port.active_mtu, NULL);
}
int tds_peer(struct stage *s, const uint8_t remote[16], uint32_t qpn, uint32_t rx_psn, uint32_t tx_psn, int *retry_init) {
    union ibv_gid gid, local;
    if (retry_init) *retry_init = 0;
    if (s->port.link_layer != IBV_LINK_LAYER_ETHERNET || !qpn || qpn > 0xffffff || rx_psn > 0xffffff || tx_psn > 0xffffff) return EINVAL;
    // Refuse a route whose slot no longer has the GID we advertised.
    if (ibv_query_gid(s->ctx, 1, s->gid_index, &local) ||
        memcmp(local.raw, s->gid.raw, sizeof(local.raw))) return EADDRNOTAVAIL;
    memcpy(gid.raw, remote, sizeof(gid.raw));
    return route(s, &gid, 0, qpn, rx_psn, tx_psn, IBV_MTU_256, retry_init);
}
uint32_t tds_qpn(struct stage *s) { return s->qp->qp_num; }
int tds_post(struct stage *s, uint64_t id, const uint8_t *src) {
    struct ibv_sge g = {.addr=(uintptr_t)s->bytes, .length=sizeof(s->bytes), .lkey=s->mr->lkey};
    if (src) {
        memcpy(s->bytes, src, sizeof(s->bytes));
        struct ibv_send_wr w = {0}, *bad = NULL;
        w.wr_id = id; w.sg_list = &g; w.num_sge = 1; w.opcode = IBV_WR_SEND; w.send_flags = IBV_SEND_SIGNALED;
        return ibv_post_send(s->qp, &w, &bad) ? EIO : 0;
    }
    struct ibv_recv_wr w = {0}, *bad = NULL;
    w.wr_id = id; w.sg_list = &g; w.num_sge = 1;
    return ibv_post_recv(s->qp, &w, &bad) ? EIO : 0;
}
// Terminal for this dedicated QP. A successful modification does not mean a
// WR completed: the caller still has to consume its own attributed completion.
int tds_flush(struct stage *s) {
    struct ibv_qp_attr a = {0}; a.qp_state = IBV_QPS_ERR;
    return ibv_modify_qp(s->qp, &a, IBV_QP_STATE) ? EIO : 0;
}
int tds_poll(struct stage *s, uint64_t *id, uint32_t *qp, uint32_t *op, uint32_t *len) {
    struct ibv_wc wc;
    int n = ibv_poll_cq(s->cq, 1, &wc);
    if (n != 1) return n == 0 ? 0 : -1;
    *id = wc.wr_id; *qp = wc.qp_num; *op = 0; *len = 0;
    // On an error only status, wr_id, qp_num and vendor_err are defined.
    if (wc.status == IBV_WC_WR_FLUSH_ERR) { *op = 3; return 1; }
    if (wc.status != IBV_WC_SUCCESS) return 1;
    if (wc.opcode == IBV_WC_SEND) *op = 1;
    // All our QPs are RC. RXE reports GRH even for plain RC SEND/RECV;
    // unlike a UD receive, no header prefix is present in our SGE. Do not
    // accept immediate data, key invalidation, or any other flag. Rust still
    // checks the full frame length, WR ID and QP before reading the buffer.
    if (wc.opcode == IBV_WC_RECV && (wc.wc_flags == 0 || wc.wc_flags == IBV_WC_GRH)) {
        *op = 2; *len = wc.byte_len;
    }
    return 1;
}
void tds_copy(struct stage *s, uint8_t *dst) { memcpy(dst, s->bytes, sizeof(s->bytes)); }
