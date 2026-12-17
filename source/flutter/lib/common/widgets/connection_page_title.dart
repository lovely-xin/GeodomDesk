import 'package:auto_size_text/auto_size_text.dart';
import 'package:flutter/material.dart';

import '../../common.dart';

Widget getConnectionPageTitle(BuildContext context, bool isWeb) {
  return Row(
    children: [
      Flexible(
        child: AutoSizeText(
          translate('Control Remote Desktop'),
          maxLines: 1,
          overflow: TextOverflow.ellipsis,
          style: Theme.of(context)
              .textTheme
              .titleLarge
              ?.copyWith(fontWeight: FontWeight.w600, height: 1.2),
        ),
      ),
      const SizedBox(width: 6),
      Tooltip(
        waitDuration: const Duration(milliseconds: 300),
        message: translate(isWeb ? "web_id_input_tip" : "id_input_tip"),
        child: Icon(Icons.help_outline_rounded,
            size: 17,
            color: Theme.of(context).colorScheme.onSurface.withOpacity(.58)),
      ),
    ],
  );
}
