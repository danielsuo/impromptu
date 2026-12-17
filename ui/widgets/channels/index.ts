import {
  parseMentionsAndTags,
  renderPostAttachments,
  renderRichPostBody,
} from './channel_markdown';
import {
  buildMentionCandidates,
  buildSlackIndex,
  buildTagCandidates,
  displayChannel,
  extractPostDisplay,
  extractReadActor,
  isReadMarkerTag,
  isValidChannelName,
  normalizeChannelName,
  uploadPendingAttachments,
} from './channels_index';
import {
  bindSlackLiveListeners,
  ensureSlackLiveStyles,
  renderFeedBanner,
  renderPostLive,
  renderThreadLive,
} from './channel_live';
import {
  CHANNEL_DOORS,
  ensureChannelViewStyles,
  registerChannelWidgets,
  renderChannelFeedWidget,
  renderChannelsWidget,
  renderThreadWidget,
} from './channel_views';
import { setChannelsHost, type ChannelsHostAdapter } from './types';

export {
  parseMentionsAndTags,
  renderPostAttachments,
  renderRichPostBody,
  buildMentionCandidates,
  buildSlackIndex,
  buildTagCandidates,
  displayChannel,
  extractPostDisplay,
  extractReadActor,
  isReadMarkerTag,
  isValidChannelName,
  normalizeChannelName,
  uploadPendingAttachments,
  bindSlackLiveListeners,
  ensureSlackLiveStyles,
  renderFeedBanner,
  renderPostLive,
  renderThreadLive,
  CHANNEL_DOORS,
  ensureChannelViewStyles,
  registerChannelWidgets,
  renderChannelFeedWidget,
  renderChannelsWidget,
  renderThreadWidget,
  setChannelsHost,
  type ChannelsHostAdapter,
};

/** Public feature bundle returned when registering `ui/widgets/channels/`. */
export interface ChannelsFeatureHandle {
  md: {
    parseMentionsAndTags: typeof parseMentionsAndTags;
    renderRichPostBody: typeof renderRichPostBody;
    renderPostAttachments: typeof renderPostAttachments;
  };
  index: {
    normalizeChannelName: typeof normalizeChannelName;
    isValidChannelName: typeof isValidChannelName;
    displayChannel: typeof displayChannel;
    extractReadActor: typeof extractReadActor;
    isReadMarkerTag: typeof isReadMarkerTag;
    buildSlackIndex: typeof buildSlackIndex;
    extractPostDisplay: typeof extractPostDisplay;
    buildMentionCandidates: typeof buildMentionCandidates;
    buildTagCandidates: typeof buildTagCandidates;
    uploadPendingAttachments: typeof uploadPendingAttachments;
  };
  live: {
    renderPostLive: typeof renderPostLive;
    renderFeedBanner: typeof renderFeedBanner;
    renderThreadLive: typeof renderThreadLive;
  };
  views: {
    renderChannelsWidget: typeof renderChannelsWidget;
    renderChannelFeedWidget: typeof renderChannelFeedWidget;
    renderThreadWidget: typeof renderThreadWidget;
  };
}

/** Bind the host adapter and register the `channels`, `channel-feed`, and `thread` widgets. */
export function registerChannelsFeature(host: ChannelsHostAdapter): ChannelsFeatureHandle {
  setChannelsHost(host);
  bindSlackLiveListeners();
  registerChannelWidgets();
  return {
    md: {
      parseMentionsAndTags,
      renderRichPostBody,
      renderPostAttachments,
    },
    index: {
      normalizeChannelName,
      isValidChannelName,
      displayChannel,
      extractReadActor,
      isReadMarkerTag,
      buildSlackIndex,
      extractPostDisplay,
      buildMentionCandidates,
      buildTagCandidates,
      uploadPendingAttachments,
    },
    live: {
      renderPostLive,
      renderFeedBanner,
      renderThreadLive,
    },
    views: {
      renderChannelsWidget,
      renderChannelFeedWidget,
      renderThreadWidget,
    },
  };
}
